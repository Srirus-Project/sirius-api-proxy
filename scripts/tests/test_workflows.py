"""Rules of .github/workflows that actionlint does not check. Reads the files as text: PyYAML is not
part of Python, and all of them use the same two-space layout."""
from pathlib import Path
import re
import unittest

WORKFLOWS = Path(__file__).resolve().parents[2] / ".github" / "workflows"
WRITE_PERMISSION = re.compile(r"^ +[\w-]+: write$", flags=re.MULTILINE)


def jobs(name):
    """Job id -> text of the job."""
    body = (WORKFLOWS / name).read_text(encoding="utf-8").split("\njobs:\n", 1)[1]
    parts = re.split(r"^  ([\w-]+):\n", body, flags=re.MULTILINE)
    return dict(zip(parts[1::2], parts[2::2]))


class Workflows(unittest.TestCase):
    def test_ci_ok_needs_every_other_job(self):
        ci = jobs("ci.yml")
        gate = ci.pop("ci-ok")
        needs = re.search(r"^    needs: \[(.*)\]$", gate, flags=re.MULTILINE).group(1).split(", ")
        self.assertGreater(len(ci), 1)
        self.assertEqual(sorted(needs), sorted(ci))
        self.assertIn("\n    if: always()\n", gate)
        self.assertIn("name: CI OK\n", gate)
        release_gate = jobs("release.yml")["gate"]
        self.assertIn('wait-for-check.py ci.yml "CI OK"', release_gate)
        self.assertIn("\n      actions: read\n", release_gate)

    def test_only_release_jobs_behind_the_gate_can_write(self):
        release = jobs("release.yml")
        writers = [job for job, text in release.items() if WRITE_PERMISSION.search(text)]
        self.assertEqual(writers, ["image", "publish"])
        for job in writers:
            self.assertRegex(release[job], r"\n    needs: \[gate, build\b.*\]\n")
        for path in WORKFLOWS.glob("*.yml"):
            if path.name != "release.yml":
                self.assertIsNone(WRITE_PERMISSION.search(path.read_text(encoding="utf-8")), path.name)

    def test_every_cargo_command_covers_the_workspace_or_names_the_program(self):
        """A crate that a command leaves out would lose its tests without any failure."""
        files = [*WORKFLOWS.glob("*.yml"), WORKFLOWS.parents[1] / "scripts" / "test-gate.sh"]
        commands = [line.strip() for path in files for line in path.read_text(encoding="utf-8").splitlines()
                    if re.search(r"\bcargo\b.* (build|check|clippy|test)\b", line)]
        self.assertGreaterEqual(len(commands), 7)
        for command in commands:
            self.assertIn("--locked", command)
            self.assertRegex(command, r" (--workspace|-p sirius-api-proxy)\b")

    def test_smoke_tested_image_has_fresh_packages_and_is_the_published_one(self):
        steps = re.split(r"^      - name: ", jobs("docker.yml")["docker"], flags=re.MULTILINE)
        smoke, publish = [step for step in steps if "docker/build-push-action@" in step]
        self.assertIn("\n          no-cache-filters: runtime\n", smoke)
        self.assertIn("\n          push: true\n", publish)
        self.assertNotIn("cache-from", publish)
        dockerfile = (WORKFLOWS.parents[1] / "Dockerfile").read_text(encoding="utf-8")
        self.assertRegex(dockerfile.rsplit("\nFROM ", 1)[1], r"^alpine:[\d.]+ AS runtime\n")

    def test_actions_are_pinned_to_a_commit_with_a_version_comment(self):
        for path in WORKFLOWS.glob("*.yml"):
            uses = re.findall(r"^\s+(?:- )?uses: (.*)$", path.read_text(encoding="utf-8"), flags=re.MULTILINE)
            self.assertTrue(uses, path.name)
            for action in uses:
                if not action.startswith("./"):
                    self.assertRegex(action, r"^[\w./-]+@[0-9a-f]{40} # (v\d+\.\d+\.\d+|stable)$", path.name)

    def test_every_job_on_a_runner_has_a_time_limit(self):
        for path in WORKFLOWS.glob("*.yml"):
            for job, text in jobs(path.name).items():
                limits = re.findall(r"^    timeout-minutes: \d+$", text, flags=re.MULTILINE)
                self.assertEqual(len(limits), 1 if "\n    runs-on: " in text else 0, f"{path.name}: {job}")


if __name__ == "__main__":
    unittest.main()
