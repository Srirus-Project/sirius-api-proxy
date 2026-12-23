"""wait-for-check.py against a local stand-in for the GitHub API."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import unittest
from urllib.parse import parse_qs, urlsplit

SCRIPT = Path(__file__).resolve().parents[1] / "wait-for-check.py"
TOKEN = "synthetic-token"


def run(conclusion, started=1, app="github-actions"):
    return {"id": started, "app": {"slug": app}, "started_at": f"2026-01-01T00:00:{started:02}Z",
            "status": "completed" if conclusion else "in_progress", "conclusion": conclusion}


class WaitForCheck(unittest.TestCase):
    def wait(self, *answers, timeout="5"):
        """Give one answer per query, the last one again and again. An integer is an HTTP error."""
        requests = []

        class Api(BaseHTTPRequestHandler):
            def do_GET(self):
                answer = answers[min(len(requests), len(answers) - 1)]
                requests.append((self.path, self.headers["Authorization"]))
                self.send_response(answer if isinstance(answer, int) else 200)
                self.end_headers()
                if not isinstance(answer, int):
                    self.wfile.write(json.dumps({"check_runs": answer}).encode())

            def log_message(self, *args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Api)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            env = {**os.environ, "GITHUB_API_URL": f"http://127.0.0.1:{server.server_port}", "GITHUB_TOKEN": TOKEN,
                   "GITHUB_REPOSITORY": "example/project", "GITHUB_SHA": "c0ffee", "no_proxy": "127.0.0.1"}
            result = subprocess.run(
                [sys.executable, str(SCRIPT), "CI OK", "--interval", "0.01", "--timeout", timeout],
                env=env, capture_output=True, text=True, timeout=60)
        finally:
            server.shutdown()
            server.server_close()
        self.assertNotIn(TOKEN, result.stdout + result.stderr)
        for path, authorization in requests:
            self.assertEqual(authorization, f"Bearer {TOKEN}")
            self.assertEqual(urlsplit(path).path, "/repos/example/project/commits/c0ffee/check-runs")
            self.assertEqual(parse_qs(urlsplit(path).query)["check_name"], ["CI OK"])
        return result, len(requests)

    def test_waits_through_missing_unfinished_and_failed_queries(self):
        result, requests = self.wait([], 502, [run(None)], [run("success")])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(requests, 4)

    def test_any_other_conclusion_fails_at_once(self):
        for conclusion in ["failure", "cancelled", "skipped", "timed_out"]:
            with self.subTest(conclusion=conclusion):
                result, requests = self.wait([run(conclusion)])
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("has not passed", result.stderr)
                self.assertEqual(requests, 1)

    def test_newest_run_decides_after_all_have_finished(self):
        self.assertEqual(self.wait([run("success", 2), run("failure", 1)])[0].returncode, 0)
        self.assertNotEqual(self.wait([run("success", 1), run("failure", 2)])[0].returncode, 0)
        result, requests = self.wait([run("success", 1), run(None, 2)], [run("success", 1), run("failure", 2)])
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(requests, 2)

    def test_time_limit_and_checks_of_other_apps(self):
        for answer in [[], [run(None)], [run("success", app="other")], 403]:
            with self.subTest(answer=answer):
                result, _ = self.wait(answer, timeout="0.2")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("has no result after 0.2 seconds", result.stderr)


if __name__ == "__main__":
    unittest.main()
