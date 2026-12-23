"""wait-for-check.py against a local stand-in for the GitHub API."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import unittest
from urllib.parse import parse_qs, urlsplit

SCRIPT = Path(__file__).resolve().parents[1] / "wait-for-check.py"
TOKEN = "synthetic-token"
API = "/repos/example/project/actions"


def run(number, conclusion, event="push", job=True):
    """A run and its "CI OK". GitHub lists that job only once the jobs it needs have finished, so an
    unfinished run (conclusion None) does not have it."""
    jobs = [{"name": "Rust checks", "conclusion": "success"}]
    if conclusion and job:
        jobs.append({"name": "CI OK", "conclusion": conclusion})
    return {"id": number, "event": event, "status": "completed" if conclusion else "in_progress",
            "conclusion": conclusion, "jobs": jobs}


class WaitForCheck(unittest.TestCase):
    def wait(self, *answers, timeout="5"):
        """Give one list of runs per query, the last one again and again. An integer is an HTTP error."""
        requests, queries = [], []

        class Api(BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append((self.path, self.headers["Authorization"]))
                path = urlsplit(self.path).path
                if path == f"{API}/workflows/ci.yml/runs":
                    answer = answers[min(len(queries), len(answers) - 1)]
                    queries.append(answer)
                    body = answer if isinstance(answer, int) else {"workflow_runs": answer}
                else:
                    number = int(re.fullmatch(rf"{API}/runs/(\d+)/jobs", path).group(1))
                    body = {"jobs": next(r["jobs"] for r in queries[-1] if r["id"] == number)}
                self.send_response(body if isinstance(body, int) else 200)
                self.end_headers()
                if not isinstance(body, int):
                    self.wfile.write(json.dumps(body).encode())

            def log_message(self, *args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Api)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            env = {**os.environ, "GITHUB_API_URL": f"http://127.0.0.1:{server.server_port}", "GITHUB_TOKEN": TOKEN,
                   "GITHUB_REPOSITORY": "example/project", "GITHUB_SHA": "c0ffee", "no_proxy": "127.0.0.1"}
            result = subprocess.run(
                [sys.executable, str(SCRIPT), "ci.yml", "CI OK", "--interval", "0.01", "--timeout", timeout],
                env=env, capture_output=True, text=True, timeout=60)
        finally:
            server.shutdown()
            server.server_close()
        self.assertNotIn(TOKEN, result.stdout + result.stderr)
        for path, authorization in requests:
            self.assertEqual(authorization, f"Bearer {TOKEN}")
            if "/workflows/" in path:
                self.assertEqual(parse_qs(urlsplit(path).query)["head_sha"], ["c0ffee"])
        return result, len(queries)

    def assert_passes(self, *answers):
        result, queries = self.wait(*answers)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(queries, len(answers))

    def assert_fails(self, *answers):
        result, queries = self.wait(*answers)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("has not passed", result.stderr)
        self.assertEqual(queries, len(answers))

    def assert_keeps_waiting(self, answer):
        result, _ = self.wait(answer, timeout="0.2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("has no result after 0.2 seconds", result.stderr)

    def test_waits_through_missing_unfinished_and_failed_queries(self):
        self.assert_passes([], 502, [run(1, None)], [run(1, "success")])

    def test_any_other_conclusion_fails_at_once(self):
        for conclusion in ["failure", "cancelled", "skipped", "timed_out"]:
            with self.subTest(conclusion=conclusion):
                self.assert_fails([run(1, conclusion)])

    def test_a_finished_run_without_the_job_fails_at_once(self):
        self.assert_fails([run(1, "success", job=False)])

    def test_newest_run_decides_after_all_have_finished(self):
        self.assert_passes([run(2, "success"), run(1, "failure")])
        self.assert_fails([run(1, "success"), run(2, "failure")])

    def test_an_older_result_does_not_decide_while_a_run_is_unfinished(self):
        for older in ["success", "failure"]:
            old, running = run(1, older, "workflow_dispatch"), run(2, None)
            with self.subTest(older=older):
                self.assert_keeps_waiting([running, old])
                self.assert_passes([running, old], [run(2, "success"), old])
                self.assert_fails([running, old], [run(2, "failure"), old])

    def test_pull_request_runs_do_not_count(self):
        for conclusion in ["success", "failure", None]:
            pull_request = run(2, conclusion, "pull_request")
            with self.subTest(conclusion=conclusion):
                self.assert_keeps_waiting([pull_request])
                self.assert_passes([pull_request, run(1, "success")])

    def test_time_limit(self):
        for answer in [[], [run(1, None)], 403]:
            with self.subTest(answer=answer):
                self.assert_keeps_waiting(answer)


if __name__ == "__main__":
    unittest.main()
