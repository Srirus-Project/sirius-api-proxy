#!/usr/bin/env python3
"""Wait until a job of a GitHub Actions workflow has passed on the current commit; fail when it has not.

The release workflow uses this for the job "CI OK" of ci.yml. Reads GITHUB_REPOSITORY, GITHUB_SHA and
GITHUB_TOKEN, which needs `actions: read`.
"""
import argparse
import http.client
import json
import os
import time
import urllib.parse
import urllib.request


def fetch(path, **query):
    api = os.environ.get("GITHUB_API_URL", "https://api.github.com")
    request = urllib.request.Request(
        f"{api}/repos/{os.environ['GITHUB_REPOSITORY']}/actions/{path}?{urllib.parse.urlencode(query)}",
        headers={"Accept": "application/vnd.github+json", "Authorization": f"Bearer {os.environ['GITHUB_TOKEN']}"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def state(workflow, job):
    """The conclusion of the job in the newest run, or a reason to go on waiting (second value true)."""
    # The runs come first. GitHub creates a job with `needs` only after those jobs have finished, so
    # nothing but the run itself shows that a result is still to come.
    runs = fetch(f"workflows/{urllib.parse.quote(workflow)}/runs", head_sha=os.environ["GITHUB_SHA"],
                 per_page=100)["workflow_runs"]
    # A pull request run tests the merge with the target branch, not this commit.
    runs = [r for r in runs if r["event"] != "pull_request"]
    if not runs:
        return "no run", True
    # One commit can have several runs: a manual one on a branch and the one for the push to main.
    if any(r["status"] != "completed" for r in runs):
        return "not finished", True
    newest = max(r["id"] for r in runs)
    jobs = fetch(f"runs/{newest}/jobs", filter="latest", per_page=100)["jobs"]
    return next((j["conclusion"] for j in jobs if j["name"] == job), "missing"), False


p = argparse.ArgumentParser(description=__doc__)
p.add_argument("workflow", help="file name of the workflow")
p.add_argument("job", help="name of the job")
p.add_argument("--timeout", type=float, default=1800, help="seconds to wait at most")
p.add_argument("--interval", type=float, default=20, help="seconds between two queries")
a = p.parse_args()
deadline, shown = time.monotonic() + a.timeout, None
while True:
    try:
        result, waiting = state(a.workflow, a.job)
    except (OSError, ValueError, http.client.HTTPException) as error:
        result, waiting = f"unknown, the query failed: {error}", True
    if result != shown:
        print(f"{a.job}: {result}", flush=True)
        shown = result
    if not waiting:
        break
    if time.monotonic() + a.interval > deadline:
        raise SystemExit(f"{a.job} has no result after {a.timeout:g} seconds: {result}")
    time.sleep(a.interval)
if result != "success":
    raise SystemExit(f"{a.job} has not passed on this commit. Rerun CI, then rerun this job.")
