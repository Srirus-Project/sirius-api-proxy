#!/usr/bin/env python3
"""Wait until a GitHub Actions check of the current commit has passed; fail when it has not.

The release workflow uses this for "CI OK". Reads GITHUB_REPOSITORY, GITHUB_SHA and GITHUB_TOKEN,
which needs `checks: read`.
"""
import argparse
import http.client
import json
import os
import time
import urllib.parse
import urllib.request


def fetch_runs(check):
    api = os.environ.get("GITHUB_API_URL", "https://api.github.com")
    query = urllib.parse.urlencode({"check_name": check, "filter": "latest", "per_page": 100})
    request = urllib.request.Request(
        f"{api}/repos/{os.environ['GITHUB_REPOSITORY']}/commits/{os.environ['GITHUB_SHA']}/check-runs?{query}",
        headers={"Accept": "application/vnd.github+json", "Authorization": f"Bearer {os.environ['GITHUB_TOKEN']}"})
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)["check_runs"]


def state(runs):
    """The conclusion of the newest run, or a reason to go on waiting (second value true)."""
    # Other apps can report a check with the same name.
    runs = [r for r in runs if (r.get("app") or {}).get("slug") == "github-actions"]
    if not runs:
        return "missing", True
    # One commit can have a run for its pull request and one for the push to main.
    if any(r["status"] != "completed" for r in runs):
        return "not finished", True
    return max(runs, key=lambda r: (r["started_at"], r["id"]))["conclusion"], False


p = argparse.ArgumentParser(description=__doc__)
p.add_argument("check", help="name of the check")
p.add_argument("--timeout", type=float, default=1800, help="seconds to wait at most")
p.add_argument("--interval", type=float, default=20, help="seconds between two queries")
a = p.parse_args()
deadline, shown = time.monotonic() + a.timeout, None
while True:
    try:
        result, waiting = state(fetch_runs(a.check))
    except (OSError, ValueError, http.client.HTTPException) as error:
        result, waiting = f"unknown, the query failed: {error}", True
    if result != shown:
        print(f"{a.check}: {result}", flush=True)
        shown = result
    if not waiting:
        break
    if time.monotonic() + a.interval > deadline:
        raise SystemExit(f"{a.check} has no result after {a.timeout:g} seconds: {result}")
    time.sleep(a.interval)
if result != "success":
    raise SystemExit(f"{a.check} has not passed on this commit. Rerun CI, then rerun this job.")
