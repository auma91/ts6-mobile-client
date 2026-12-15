"""Reuse evidence only for the standalone, synthetic Android preview on Windows pushes."""

import json
import os
import subprocess
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = "auma91/ts6-mobile-client"
BRANCH = "refs/heads/codex/windows-integration"
WORKFLOW = ".github/workflows/android-preview.yml"
BUILD_STEP = "Compile both debug APKs and run JVM tests and Android lint"
# Reviewed standalone Gradle tree. Remove reuse when the app consumes the engine.
PREVIEW_TREE = "5b9b923b76d2c7dad79eaa5cd490c691d1b66a17"
INPUTS = ("android", WORKFLOW, "scripts/preview_evidence.py", ".gitattributes", ".gitmodules")


def command(*args):
    # Never resolve an executable or load its libraries from the checkout.
    tools = {
        "git": (r"C:\Program Files\Git\cmd\git.exe", "-C", os.environ["GITHUB_WORKSPACE"]),
        "gh": (r"C:\Program Files\GitHub CLI\gh.exe",),
    }
    command_line = (*tools[args[0]], *args[1:])
    return subprocess.check_output(command_line, cwd=os.environ["RUNNER_TEMP"],
                                   text=True, stderr=subprocess.PIPE, timeout=15).strip()


def api(path):
    return json.loads(command("gh", "api", f"repos/{REPO}/actions/{path}"))


def baseline(env, now):
    if (env.get("GITHUB_EVENT_NAME"), env.get("GITHUB_REF"), env.get("GITHUB_REPOSITORY")) != (
        "push", BRANCH, REPO
    ):
        return None
    if command("git", "rev-parse", "HEAD") != env["GITHUB_SHA"]:
        return None
    if command("git", "rev-parse", "HEAD:android") != PREVIEW_TREE:
        return None

    master = command("git", "rev-parse", "refs/remotes/origin/master")
    # The pinned subtree alone misses a second top-level spelling that
    # aliases the same Windows directory. Check both committed trees.
    for ref in (master, "HEAD"):
        roots = command("git", "ls-tree", "--name-only", "-z", ref).split("\0")
        if [p for p in roots if p.rstrip(" .").casefold() == "android"] != ["android"]:
            return None
    command("git", "diff", "--quiet", "--no-ext-diff", "--ignore-submodules=none",
            master, "HEAD", "--", *(f":(icase,literal){path}" for path in INPUTS))
    url = "workflows/android-preview.yml/runs?branch=master&event=push&per_page=1"
    run = api(url)["workflow_runs"][0]
    expected = {"event": "push", "head_branch": "master", "head_sha": master,
                "path": WORKFLOW, "status": "completed", "conclusion": "success"}
    if any(run[k] != value for k, value in expected.items()):
        return None
    if run["head_repository"]["full_name"] != REPO:
        return None
    if not isinstance(run["created_at"], str):
        return None
    age = now - datetime.fromisoformat(run["created_at"].replace("Z", "+00:00"))
    if not timedelta() <= age <= timedelta(days=1):
        return None

    run_id, attempt = run["id"], run["run_attempt"]
    if any(type(value) is not int or value <= 0 for value in (run_id, attempt)):
        return None
    jobs = api(f"runs/{run_id}/attempts/{attempt}/jobs")["jobs"]
    for job in jobs:
        if (job["name"], job["head_sha"], job["conclusion"]) != ("android-preview", master, "success"):
            continue
        if any(step["name"] == BUILD_STEP and step["conclusion"] == "success" for step in job["steps"]):
            return f"https://github.com/{REPO}/actions/runs/{run_id}/attempts/{attempt}"
    return None


def main():
    try:
        link = baseline(os.environ, datetime.now(timezone.utc))
    except (OSError, LookupError, TypeError, ValueError, OverflowError, subprocess.SubprocessError):
        link = None
    if not link:
        print("No verified matching Android preview. Running the full build.")
        return
    message = f"Unchanged demo inputs. Reusing [master Android build and lint]({link}). No APK built here."
    print(message)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
        print(message, file=summary)
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        print("reuse=true", file=output)


if __name__ == "__main__":
    main()
