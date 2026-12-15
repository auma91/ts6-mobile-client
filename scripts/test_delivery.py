"""Exercise the coordinator offline. No GitHub writes, worker launches or credentials."""
from copy import deepcopy
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import delivery_capacity as cap
import verified_delivery as flow


HEAD = "1" * 40
BASE = "2" * 40
MERGED = "3" * 40
RULES = json.loads((Path(__file__).resolve().parents[1] / ".github/verified-delivery.json").read_text())["rules"]


class Delivery(unittest.TestCase):
    def setUp(self):
        silent = patch("builtins.print")
        silent.start()
        self.addCleanup(silent.stop)
        self.record = dict(repo=flow.REPO, head=HEAD, base=BASE, pr=12, scope="routine",
                           acceptance="fixture only", verification="test fixture", privacy="test fixture",
                           approved=True, blockers=[], implementation=["writer"],
                           reviews=[dict(head=HEAD, base=BASE, result="PASS", findings=[],
                                         worker=w, report=f"test fixture {w}", guard_verified=True,
                                         model="gpt-6.2-sol", effort="high") for w in ("one", "two")])
        empty = {"pageInfo": {"hasNextPage": False}, "nodes": []}
        self.pr = dict(state="OPEN", id="node", isDraft=True, headRefOid=HEAD, baseRefOid=BASE,
                       headRepository={"nameWithOwner": flow.REPO}, author={"login": flow.OWNER},
                       baseRefName="master", headRefName="codex/demo", mergeable="MERGEABLE",
                       reviewDecision=None, autoMergeRequest=None, reviewRequests={"totalCount": 0},
                       reviewThreads=deepcopy(empty), latestReviews=deepcopy(empty))
        self.runs = [{"head_sha": HEAD, "name": name, "status": "completed", "conclusion": "success",
                      "app": {"id": flow.ACTIONS}} for name in ("repository-setup", "session-contract")]
        self.root = ["Cargo.toml"]
        self.master = BASE
        self.calls = []

    def fake(self, path, method="GET", **data):
        if path == "graphql":
            if data["query"].startswith("mutation"):
                self.calls.append("ready")
                self.pr["isDraft"] = False
                return {"data": {"markPullRequestReadyForReview": {"pullRequest": self.pr}}}
            return {"data": {"repository": {"pullRequest": self.pr}}}
        if path == "git/ref/heads/master":
            return {"object": {"sha": self.master}}
        if path == "user":
            return {"login": flow.OWNER}
        if path == "rules/branches/master":
            return RULES
        if path == f"compare/{BASE}...{HEAD}?per_page=1":
            return {"status": "ahead", "merge_base_commit": {"sha": BASE}}
        if path == f"git/trees/{HEAD}":
            return {"truncated": False, "tree": [{"path": name} for name in self.root]}
        if path == f"commits/{HEAD}/check-runs?per_page=100":
            return {"check_runs": self.runs, "total_count": len(self.runs)}
        if path == f"commits/{HEAD}/status?per_page=100":
            return {"statuses": []}
        if path == f"statuses/{HEAD}":
            self.assertEqual(method, "POST")
            self.assertEqual(data["context"], flow.CONTEXT)
            self.assertNotIn("test fixture", str(data))
            self.assertIn(data["state"], ("success", "failure"))
            self.calls.append("review" if data["state"] == "success" else "hold")
            return {}
        if path == "pulls/12/merge":
            self.assertEqual((method, data["sha"]), ("PUT", HEAD))
            self.calls.append("merge")
            return {"merged": True, "sha": MERGED}
        if path == "pulls/12":
            return {"merged": True, "head": {"sha": HEAD}, "merge_commit_sha": MERGED}
        self.fail(path)

    def test_dry_run_then_exact_merge(self):
        with patch.object(flow, "api", self.fake):
            flow.deliver(12, HEAD, BASE, self.record)
            self.assertEqual(self.calls, [])
            flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "merge"])

    def test_bad_record_never_contacts_github(self):
        for field, value in (("pr", 13), ("head", BASE), ("base", HEAD), ("scope", "release"),
                             ("blockers", ["mic"]), ("approved", False), ("reviews", []),
                             ("implementation", ["one"]), ("acceptance", ""), ("privacy", "")):
            with self.subTest(field=field), patch.object(flow, "api") as api, self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, {**self.record, field: value}, True)
            api.assert_not_called()
        for field, value in (("worker", " ONE "), ("head", BASE), ("base", HEAD),
                             ("report", "test fixture one"), ("guard_verified", False),
                             ("model", "unexpected"), ("findings", ["bug"]), ("result", "WAIT")):
            record = deepcopy(self.record)
            record["reviews"][1][field] = value
            with self.subTest(field=field), self.assertRaises(flow.Hold):
                flow.check_record(record, 12, HEAD, BASE)

    def test_conflicts_reviews_and_wrong_target(self):
        for change in ({"baseRefName": "dev"}, {"headRefOid": BASE}, {"baseRefOid": HEAD},
                       {"mergeable": "CONFLICTING"}, {"mergeable": "UNKNOWN"},
                       {"headRepository": {"nameWithOwner": "external/fork"}},
                       {"reviewDecision": "CHANGES_REQUESTED"}, {"reviewRequests": {"totalCount": 1}}):
            with self.assertRaises(flow.Hold):
                flow.check_pr({**self.pr, **change}, HEAD, BASE)
        self.pr["reviewThreads"]["nodes"].append({"isResolved": False})
        with self.assertRaises(flow.Hold):
            flow.check_pr(self.pr, HEAD, BASE)

    def test_head_change_between_review_and_merge(self):
        def race(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if path.startswith("statuses/"):
                self.pr["headRefOid"] = MERGED
            return result
        with patch.object(flow, "api", race), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_all_present_products_need_their_jobs(self):
        for directory, job in (("qa", "synthetic-profiles"), ("android", "android-preview")):
            self.root.append(directory)
            with self.subTest(job=job), patch.object(flow, "api", self.fake):
                with self.assertRaisesRegex(flow.Hold, job):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertFalse(self.calls)
                self.runs.append({**self.runs[0], "name": job})
                flow.verify(12, HEAD, BASE)

    def test_master_moved_before_promotion(self):
        self.master = MERGED
        with patch.object(flow, "api", self.fake), self.assertRaisesRegex(flow.Hold, "master"):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertFalse(self.calls)

    def test_master_moved_after_attestation(self):
        def race(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if path.startswith("statuses/"):
                self.master = MERGED
            return result
        with patch.object(flow, "api", race), self.assertRaisesRegex(flow.Hold, "master"):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_failed_merge_withdraws_success_and_never_retries(self):
        def reject(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if path == "pulls/12/merge":
                return {"merged": False}
            return result
        with patch.object(flow, "api", reject), self.assertRaisesRegex(flow.Hold, "unconfirmed"):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "merge", "hold"])

    def test_ambiguous_attestation_is_held(self):
        def timeout(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if kwargs.get("state") == "success":
                raise TimeoutError()
            return result
        with patch.object(flow, "api", timeout), self.assertRaises(TimeoutError):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])


    def test_missing_failed_and_spoofed_ci(self):
        for change in ({"app": {"id": 0}}, {"conclusion": "failure"}, {"status": "queued"},
                       {"name": "unrelated"}, {"head_sha": BASE}):
            self.runs[1] = {**self.runs[0], "name": "session-contract", **change}
            with patch.object(flow, "api", self.fake), self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertFalse(self.calls)
        self.runs.pop()
        with patch.object(flow, "api", self.fake), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        with self.assertRaises(flow.Hold):
            flow.check_rules([])


class Pool(unittest.TestCase):
    def test_ramp_and_review_priority(self):
        counts = dict(writers=2, reviewers=0, ready=20, reviews_due=2, failures=0, verified=True)
        for batches, limit in [(0, 4), (1, 4), (2, 6), (4, 8), (40, 8)]:
            result = cap.seats(**counts, clean_batches=batches)
            self.assertEqual(result, dict(limit=limit, add_writers=limit-4, add_reviewers=2))
        counts.update(writers=6, reviews_due=0)
        self.assertEqual(cap.seats(**counts, clean_batches=4)["add_writers"], 0)

    def test_stop_and_backoff(self):
        for failures in (0, 1, 2, 3, 20):
            result = cap.seats(writers=2, reviewers=1, ready=6, reviews_due=2,
                               clean_batches=5, failures=failures, verified=failures > 0)
            self.assertEqual(result["add_writers"] + result["add_reviewers"], 0)
            self.assertLessEqual(result["probe_after_seconds"], 600)


if __name__ == "__main__":
    unittest.main()
