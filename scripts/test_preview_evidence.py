"""Exercise the evidence gate without GitHub, Gradle, or any credentials."""

import io
import os
import subprocess
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import preview_evidence as preview

NOW = datetime(2026, 12, 15, 15, tzinfo=timezone.utc)


class PreviewEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.env = dict(GITHUB_REPOSITORY=preview.REPO, GITHUB_EVENT_NAME="push",
                        GITHUB_REF=preview.BRANCH, GITHUB_SHA="a" * 40)
        self.run_info = dict(event="push", head_branch="master", head_sha="b" * 40,
                             head_repository={"full_name": preview.REPO}, path=preview.WORKFLOW,
                             status="completed", conclusion="success", id=12, run_attempt=2,
                             created_at="2026-12-15T14:10:00Z")
        self.step = dict(name=preview.BUILD_STEP, conclusion="success")
        self.job = dict(name="android-preview", head_sha="b" * 40, conclusion="success",
                        steps=[self.step])
        self.tree = preview.PREVIEW_TREE
        self.changed = False
        self.roots = {"HEAD": "android\0scripts\0", "b" * 40: "android\0scripts\0"}

    def command(self, *args):
        if args[:4] == ("git", "ls-tree", "--name-only", "-z"):
            return self.roots[args[4]]
        if args[0:2] == ("git", "diff"):
            paths = args[args.index("--") + 1:]
            self.assertTrue(all(p.startswith(":(icase,literal)") for p in paths))
            self.assertEqual({p.removeprefix(":(icase,literal)") for p in paths},
                             {"android", ".github/workflows/android-preview.yml",
                              "scripts/preview_evidence.py", ".gitattributes", ".gitmodules"})
            if self.changed:
                raise subprocess.CalledProcessError(1, args)
            return ""
        return {"HEAD": "a" * 40, "HEAD:android": self.tree,
                "refs/remotes/origin/master": "b" * 40}[args[-1]]

    def api(self, path):
        if path.startswith("workflows/"):
            return {"workflow_runs": [self.run_info]}
        self.assertEqual(path, "runs/12/attempts/2/jobs")
        return {"jobs": [self.job]}

    def check(self):
        with patch.object(preview, "command", self.command), patch.object(preview, "api", self.api):
            return preview.baseline(self.env, NOW)

    def test_matching_full_build(self):
        self.assertEqual(self.check(), f"https://github.com/{preview.REPO}/actions/runs/12/attempts/2")

    def test_only_windows_integration_pushes(self):
        for key, value in (("GITHUB_REF", "refs/heads/master"), ("GITHUB_EVENT_NAME", "pull_request"),
                           ("GITHUB_REPOSITORY", "other/fork"), ("GITHUB_SHA", "c" * 40)):
            with self.subTest(key=key), patch.dict(self.env, {key: value}):
                self.assertIsNone(self.check())

    def test_changed_app_even_if_master_changed_too(self):
        self.tree = "c" * 40
        self.assertIsNone(self.check())

    def test_ambiguous_windows_preview_directory_on_either_side(self):
        for ref in self.roots:
            for extra in ("Android", "ANDROID", "android.", "android "):
                with self.subTest(ref=ref, extra=extra), patch.dict(
                        self.roots, {ref: f"{extra}\0android\0scripts\0"}):
                    self.assertIsNone(self.check())

    def test_untrusted_or_stale_run(self):
        for k, v in (("head_sha", "c" * 40), ("head_branch", "other"), ("event", "pull_request"),
                     ("head_repository", {"full_name": "other/fork"}), ("path", "other.yml"),
                     ("status", "in_progress"), ("conclusion", "failure"),
                     ("created_at", "2026-12-14T14:59:59Z"), ("created_at", "2026-12-16T15:00:00Z")):
            with self.subTest(key=k), patch.dict(self.run_info, {k: v}):
                self.assertIsNone(self.check())

    def test_full_build_must_have_run(self):
        for obj, key, value in ((self.job, "head_sha", "a" * 40), (self.job, "name", "other"),
                                (self.job, "conclusion", "failure"), (self.job, "steps", []),
                                (self.step, "conclusion", "skipped"), (self.step, "name", "other")):
            with self.subTest(key=key), patch.dict(obj, {key: value}):
                self.assertIsNone(self.check())

    def test_malformed_run_cannot_authorize_reuse(self):
        for key, value in (("created_at", None), ("created_at", True),
                           ("id", False), ("run_attempt", 0), ("run_attempt", "2")):
            with self.subTest(key=key), patch.dict(self.run_info, {key: value}):
                self.assertIsNone(self.check())

    def test_lookup_is_isolated_and_failure_runs_both_build_steps(self):
        workflow = (Path(__file__).resolve().parents[1] / preview.WORKFLOW).read_text(encoding="utf-8")
        tests, build = workflow.split("\n  android-preview:\n")
        self.assertIn("test_preview_evidence.py", tests)
        self.assertNotIn("test_preview_evidence.py", build)
        self.assertIn("Set-Location -LiteralPath $env:RUNNER_TEMP", build)
        self.assertIn(r"& 'C:\Program Files\Git\cmd\git.exe' -C $env:GITHUB_WORKSPACE "
                      "show refs/remotes/origin/master:scripts/preview_evidence.py | python -IB -", build)
        self.assertIn("continue-on-error: true", build.split("id: preview")[1].split("- name:")[0])
        gate = "if: steps.preview.outcome != 'success' || steps.preview.outputs.reuse != 'true'"
        self.assertEqual(build.count(gate), 2)

    def test_tools_use_installed_paths_outside_the_checkout(self):
        env = {"GITHUB_WORKSPACE": r"D:\checkout", "RUNNER_TEMP": r"D:\temp"}
        with patch.dict(os.environ, env, clear=True), patch.object(subprocess, "check_output") as run:
            preview.command("git", "rev-parse", "HEAD")
            self.assertEqual(run.call_args.args[0], (r"C:\Program Files\Git\cmd\git.exe", "-C",
                                                      env["GITHUB_WORKSPACE"], "rev-parse", "HEAD"))
            self.assertEqual(run.call_args.kwargs["cwd"], env["RUNNER_TEMP"])
            preview.command("gh", "api", "repos/example")
            self.assertEqual(run.call_args.args[0], (r"C:\Program Files\GitHub CLI\gh.exe",
                                                      "api", "repos/example"))
            self.assertEqual(run.call_args.kwargs["cwd"], env["RUNNER_TEMP"])

    def test_changed_inputs_and_incomplete_evidence_default_to_full_build(self):
        self.changed = True
        with patch.object(preview, "command", self.command), self.assertRaises(subprocess.CalledProcessError):
            preview.baseline(self.env, NOW)
        for error in (subprocess.CalledProcessError(1, []), subprocess.TimeoutExpired([], 15),
                      FileNotFoundError(), IndexError(), ValueError(), KeyError()):
            with self.subTest(error=error), patch.object(preview, "baseline", side_effect=error), \
                    patch("builtins.print"), patch.dict(os.environ, {}, clear=True):
                preview.main()

    def test_success_writes_marker_and_visible_source(self):
        with tempfile.TemporaryDirectory() as root:
            out, summary = Path(root) / "out", Path(root) / "summary"
            with patch.dict(os.environ, GITHUB_OUTPUT=str(out), GITHUB_STEP_SUMMARY=str(summary)), \
                    patch.object(preview, "baseline", return_value=self.check()), \
                    patch("sys.stdout", new_callable=io.StringIO):
                preview.main()
            self.assertEqual(out.read_text().splitlines(), ["reuse=true"])
            self.assertIn("runs/12/attempts/2", summary.read_text())
            self.assertIn("No APK built", summary.read_text())


if __name__ == "__main__":
    unittest.main()
