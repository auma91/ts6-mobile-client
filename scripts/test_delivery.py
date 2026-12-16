"""Exercise the coordinator offline. No GitHub writes, worker launches or credentials."""
from copy import deepcopy
import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

import delivery_capacity as cap
import verified_delivery as flow


HEAD = "1" * 40
BASE = "2" * 40
MERGED = "3" * 40
CURRENT_STATUSES = f"commits/{HEAD}/status?per_page=100"
FULL_STATUSES = f"commits/{HEAD}/statuses?per_page=100"
MERGE_COMMIT = f"git/commits/{MERGED}"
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
                       additions=40, changedFiles=2,
                       headRepository={"nameWithOwner": flow.REPO}, author={"login": flow.OWNER},
                       baseRefName="master", headRefName="codex/demo", mergeable="MERGEABLE",
                       mergeStateStatus="BLOCKED", reviewDecision=None, autoMergeRequest=None,
                       reviewRequests={"totalCount": 0},
                       reviewThreads=deepcopy(empty), latestReviews=deepcopy(empty))
        self.runs = [{"head_sha": HEAD, "name": name, "status": "completed", "conclusion": "success",
                      "app": {"id": flow.ACTIONS}}
                     for name in ("repository-setup", "session-contract", "repository-setup-windows")]
        self.root = ["Cargo.toml"]
        self.commits = [{"sha": HEAD, "parents": [{"sha": "5" * 40}, {"sha": BASE}]}]
        self.master = BASE
        self.login = flow.OWNER
        self.statuses = []
        self.calls = []
        self.merge_commit = None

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
            return {"login": self.login}
        if path == "rules/branches/master":
            return RULES
        if path == f"compare/{BASE}...{HEAD}?per_page=100":
            return {"status": "ahead", "merge_base_commit": {"sha": BASE},
                    "commits": self.commits, "ahead_by": len(self.commits), "total_commits": len(self.commits)}
        if path == f"git/trees/{HEAD}":
            return {"truncated": False, "tree": [{"path": name} for name in self.root]}
        if path == f"commits/{HEAD}/check-runs?per_page=100":
            return {"check_runs": self.runs, "total_count": len(self.runs)}
        if path == CURRENT_STATUSES:
            current = {}
            for status in self.statuses:
                current.setdefault(status["context"].casefold(),
                                   {key: status[key] for key in ("id", "context", "state")})
            return {"sha": HEAD, "total_count": len(current), "statuses": list(current.values())}
        if path == FULL_STATUSES:
            return self.statuses[:100]
        if path == f"statuses/{HEAD}":
            self.assertEqual(method, "POST")
            self.assertEqual(data["context"], flow.CONTEXT)
            self.assertNotIn("test fixture", str(data))
            self.assertIn(data["state"], ("success", "failure"))
            success = data["state"] == "success"
            self.calls.append("review" if success else "hold")
            self.pr["mergeStateStatus"] = "CLEAN" if success else "BLOCKED"
            status = {"id": max((item["id"] for item in self.statuses), default=0) + 1,
                      "context": flow.CONTEXT, "state": data["state"],
                      "creator": {"login": flow.OWNER}}
            self.statuses.insert(0, status)
            return status
        if path == "pulls/12/merge":
            self.assertEqual((method, data), ("PUT", {"sha": HEAD, "merge_method": "merge"}))
            self.calls.append("merge")
            self.merge_commit = {"sha": MERGED, "parents": [{"sha": self.master}, {"sha": HEAD}]}
            return {"merged": True, "sha": MERGED}
        if path == "pulls/12":
            return {"merged": True, "head": {"sha": HEAD}, "merge_commit_sha": MERGED}
        if path == MERGE_COMMIT:
            self.assertIsNotNone(self.merge_commit)
            return self.merge_commit
        self.fail(path)

    def fake_gh(self, command, *, input, **kwargs):
        self.assertEqual(command[:5], ["gh", "api", "--hostname", "github.com", "--method"])
        method, endpoint, *flags = command[5:]
        self.assertEqual(flags, ["--input", "-"] if input is not None else [])
        data = json.loads(input) if input is not None else {}
        if endpoint == "graphql":
            self.assertEqual(method, "POST")
            if data["query"].startswith("query"):
                self.assertIn("mergeStateStatus", data["query"])
            path = endpoint
        elif endpoint == "user":
            self.assertEqual((method, data), ("GET", {}))
            path = endpoint
        else:
            prefix = "repos/auma91/ts6-mobile-client/"
            self.assertTrue(endpoint.startswith(prefix), endpoint)
            path = endpoint.removeprefix(prefix)
            self.assertNotEqual(path, "user")
        result = self.fake(path, method, **data)
        return subprocess.CompletedProcess(command, 0, stdout=json.dumps(result))

    def test_dry_run_then_exact_merge(self):
        self.statuses = [
            {"id": 21, "context": "external", "state": "success", "creator": {"login": "ci-fixture"}},
            {"id": 20, "context": flow.CONTEXT, "state": "failure", "creator": {"login": flow.OWNER}},
            {"id": 19, "context": "EXTERNAL", "state": "failure", "creator": {"login": "ci-fixture"}},
        ]
        with patch.object(flow.subprocess, "run", side_effect=self.fake_gh) as run:
            flow.deliver(12, HEAD, BASE, self.record)
            self.assertEqual(self.calls, [])
            dry_run_calls = run.call_count
            flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "merge"])
        requests = [tuple(call.args[0][5:7]) for call in run.call_args_list]
        repo = "repos/auma91/ts6-mobile-client"
        start = requests.index(("POST", f"{repo}/statuses/{HEAD}"))
        stop = requests.index(("PUT", f"{repo}/pulls/12/merge"))
        self.assertIn(("GET", "user"), requests[:start])
        promotion = requests.index(("GET", "user")) + 1
        self.assertEqual(requests[promotion], ("POST", "graphql"))
        self.assertIn(("GET", f"{repo}/{FULL_STATUSES}"), requests[dry_run_calls:promotion])
        self.assertIn(("GET", f"{repo}/{FULL_STATUSES}"), requests[promotion + 1:start])
        for endpoint in ("rules/branches/master", f"commits/{HEAD}/check-runs?per_page=100",
                         CURRENT_STATUSES, FULL_STATUSES, "git/ref/heads/master"):
            self.assertIn(("GET", f"{repo}/{endpoint}"), requests[start + 1:stop])
        self.assertEqual(requests[stop - 3:], [
            ("GET", f"{repo}/rules/branches/master"), ("POST", "graphql"), ("GET", f"{repo}/git/ref/heads/master"),
            ("PUT", f"{repo}/pulls/12/merge"), ("GET", f"{repo}/{MERGE_COMMIT}"), ("GET", f"{repo}/pulls/12"),
        ])

    def test_small_change_needs_no_extra_evidence(self):
        self.pr.update(additions=500, changedFiles=12)
        self.record["reviews"] = self.record["reviews"][:1]
        with patch.object(flow, "api", self.fake):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "merge"])

    def test_oversize_needs_reviewer_reason_before_promotion(self):
        self.record["keep_together"] = "Writer-only rationale"
        for additions, files in [(501, 1), (1, 13)]:
            self.pr.update(additions=additions, changedFiles=files)
            for reason in (None, "  ", True):
                self.record["reviews"][0]["keep_together"] = reason
                with self.subTest(lines=additions, files=files, reason=reason), patch.object(flow, "api", self.fake):
                    with self.assertRaisesRegex(flow.Hold, "Split"):
                        flow.deliver(12, HEAD, BASE, self.record, True)
                    self.assertEqual(self.calls, [])

    def test_coupled_change_uses_existing_independent_review(self):
        self.pr.update(additions=840, changedFiles=14)
        self.record["reviews"] = self.record["reviews"][:1]
        review = self.record["reviews"][0]
        review["keep_together"] = "Both ends of the format and the compatibility fixtures must change together."
        with patch.object(flow, "api", self.fake):
            review["guard_verified"] = False
            with self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, [])
            review["guard_verified"] = True
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "merge"])

    def test_incomplete_size_cannot_promote(self):
        for field, value in (("additions", None), ("changedFiles", True), ("additions", -1)):
            with self.subTest(field=field), patch.object(flow, "api", self.fake):
                self.pr.update(additions=1, changedFiles=1)
                self.pr[field] = value
                with self.assertRaisesRegex(flow.Hold, "size"):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(self.calls, [])

    def test_recheck_size_before_attesting_and_merging(self):
        for stage, expected in [("ready", ["ready"]), ("review", ["ready", "review", "hold"])]:
            for size in (None, 501):
                self.pr.update(additions=40, isDraft=True)
                self.calls.clear()
                self.statuses.clear()

                def changed(path, *args, **kwargs):
                    if path == "rules/branches/master" and stage in self.calls:
                        self.pr["additions"] = size
                    return self.fake(path, *args, **kwargs)

                with self.subTest(stage=stage, size=size), patch.object(flow, "api", changed):
                    with self.assertRaisesRegex(flow.Hold, "size|Split"):
                        flow.deliver(12, HEAD, BASE, self.record, True)
                    self.assertEqual(self.calls, expected)

    def test_wrong_identity_never_mutates(self):
        self.login = "different-account"
        with patch.object(flow.subprocess, "run", side_effect=self.fake_gh) as run:
            with self.assertRaisesRegex(flow.Hold, "Wrong coordinator account"):
                flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(run.call_args.args[0], ["gh", "api", "--hostname", "github.com", "--method", "GET", "user"])
        self.assertEqual(self.calls, [])

    def test_existing_review_publisher_must_be_confirmed_before_promotion_or_post(self):
        for after_promotion in (False, True):
            for creator in ({"login": "different-account"}, None):
                self.calls.clear()
                self.pr["isDraft"] = True
                self.statuses = [{"id": 21, "context": flow.CONTEXT, "state": "success",
                                  "creator": {"login": flow.OWNER}}]

                def race(path, *args, **kwargs):
                    result = self.fake(path, *args, **kwargs)
                    if path == FULL_STATUSES and (not after_promotion or "ready" in self.calls):
                        return [{**result[0], "creator": creator}]
                    return result

                with self.subTest(after_promotion=after_promotion, creator=creator), patch.object(flow, "api", race):
                    with self.assertRaisesRegex(flow.Hold, "Unexpected review publisher"):
                        flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(self.calls, ["ready"] if after_promotion else [])

    def test_reserved_status_history_blocks_promotion(self):
        for context, publisher, current in ((flow.CONTEXT.upper(), flow.OWNER, True),
                                            (flow.CONTEXT.upper(), "other-user", False),
                                            (flow.CONTEXT, "other-user", False)):
            self.pr["isDraft"] = True
            self.calls.clear()
            self.statuses = [{"id": 21, "context": context, "state": "success", "creator": {"login": publisher}}]
            if not current:
                self.statuses.insert(0, {"id": 22, "context": flow.CONTEXT, "state": "success",
                                         "creator": {"login": flow.OWNER}})
            with self.subTest(context=context, publisher=publisher, current=current):
                with patch.object(flow.subprocess, "run", side_effect=self.fake_gh), self.assertRaises(flow.Hold):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(self.calls, [])

    def test_new_history_entry_missing_from_combined_blocks_promotion(self):
        def race(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if path == CURRENT_STATUSES:
                self.statuses.append({"id": 21, "context": flow.CONTEXT, "state": "success",
                                      "creator": {"login": flow.OWNER}})
            return result

        with patch.object(flow, "api", race), self.assertRaisesRegex(flow.Hold, "attestation is missing"):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, [])

    def test_alternate_case_can_supersede_between_status_reads(self):
        def race(path, *args, **kwargs):
            if path == FULL_STATUSES and "review" in self.calls:
                self.statuses.insert(0, {**self.statuses[0], "id": 99, "context": flow.CONTEXT.upper()})
            return self.fake(path, *args, **kwargs)

        with patch.object(flow, "api", race), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_reserved_rule_variant_and_competing_check_block_promotion(self):
        for defect in ("strict rule", "non-strict rule", "pinned publisher", "strict policy missing", "check run"):
            rules = deepcopy(RULES)
            status_rule = next(rule for rule in rules if rule["type"] == "required_status_checks")
            checks = status_rule["parameters"]["required_status_checks"]
            variant = {"context": flow.CONTEXT.upper()}
            self.runs = self.runs[:3]
            self.pr["isDraft"] = True
            self.calls.clear()
            if defect == "strict rule":
                checks.append(variant)
            elif defect == "non-strict rule":
                rules.append({"type": "required_status_checks", "parameters": {
                    "strict_required_status_checks_policy": False, "required_status_checks": [variant]}})
            elif defect == "pinned publisher":
                checks.append({"context": flow.CONTEXT, "integration_id": flow.ACTIONS})
            elif defect == "strict policy missing":
                status_rule["parameters"]["strict_required_status_checks_policy"] = False
            else:
                self.runs.append({**self.runs[0], "name": flow.CONTEXT.upper()})

            def live_rules(path, *args, **kwargs):
                return rules if path == "rules/branches/master" else self.fake(path, *args, **kwargs)

            with self.subTest(defect=defect):
                with patch.object(flow, "api", live_rules), self.assertRaises(flow.Hold):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(self.calls, [])

    def test_user_is_repository_scoped_for_other_methods(self):
        with patch.object(flow.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, stdout="{}")) as run:
            flow.api("user", "POST")
        self.assertEqual(run.call_args.args[0], ["gh", "api", "--hostname", "github.com", "--method", "POST",
                                                "repos/auma91/ts6-mobile-client/user"])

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

    def test_one_review_lands_and_existing_pairs_keep_their_count(self):
        for count, label in ((1, "1 independent review passed"), (2, "2 independent reviews passed")):
            with self.subTest(count=count), patch.object(flow, "api", wraps=self.fake) as api:
                record = {**self.record, "reviews": self.record["reviews"][:count]}
                self.pr["isDraft"] = True
                self.calls.clear()
                flow.deliver(12, HEAD, BASE, record, True)
                self.assertEqual(self.calls, ["ready", "review", "merge"])
                descriptions = [c.kwargs["description"] for c in api.call_args_list
                                if c.kwargs.get("state") == "success"]
                self.assertEqual(len(descriptions), 1)
                self.assertIn(label, descriptions[0])

    def test_single_review_requires_independence_and_current_evidence(self):
        review = self.record["reviews"][0]
        for change in ({"worker": " WRITER "}, {"guard_verified": False}, {"result": "WAIT"},
                       {"head": BASE}, {"base": HEAD}, {"report": " "}, {"findings": ["open"]}):
            record = {**self.record, "reviews": [{**review, **change}]}
            with self.subTest(change=change), patch.object(flow, "api") as api:
                with self.assertRaises(flow.Hold):
                    flow.deliver(12, HEAD, BASE, record, True)
                api.assert_not_called()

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

    def test_windows_setup_is_required_without_product_paths(self):
        self.root.clear()
        self.runs = [run for run in self.runs if run["name"] != "repository-setup-windows"]
        with patch.object(flow, "api", self.fake):
            with self.assertRaisesRegex(flow.Hold, "Missing required Actions checks: repository-setup-windows"):
                flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertFalse(self.calls)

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

    def test_master_move_after_final_pr_read_blocks_put(self):
        checked_status = False

        def race(path, *args, **kwargs):
            nonlocal checked_status
            result = self.fake(path, *args, **kwargs)
            if path == "graphql" and checked_status:
                self.master = MERGED
            if path == FULL_STATUSES and "review" in self.calls:
                checked_status = True
            return result

        with patch.object(flow, "api", race), self.assertRaisesRegex(flow.Hold, "master changed"):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_blocked_merge_state_can_clear_after_attestation(self):
        def delayed(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if kwargs.get("state") == "success":
                self.pr["mergeStateStatus"] = "BLOCKED"
            return result

        def propagate(seconds):
            self.pr["mergeStateStatus"] = "CLEAN"

        with patch.object(flow, "api", delayed), patch.object(flow.time, "sleep", side_effect=propagate) as sleep:
            flow.deliver(12, HEAD, BASE, self.record, True)
        sleep.assert_called_once_with(1)
        self.assertEqual(self.calls, ["ready", "review", "merge"])

    def test_missing_unknown_or_blocked_merge_state_withdraws_attestation(self):
        for state in (None, "UNKNOWN", "DIRTY", "UNSTABLE", "BLOCKED"):
            def unavailable(path, *args, **kwargs):
                result = self.fake(path, *args, **kwargs)
                if kwargs.get("state") == "success":
                    if state is None:
                        self.pr.pop("mergeStateStatus")
                    else:
                        self.pr["mergeStateStatus"] = state
                return result

            self.calls.clear()
            self.pr["isDraft"] = True
            with self.subTest(state=state), patch.object(flow, "api", unavailable), patch.object(flow.time, "sleep") as sleep:
                with self.assertRaisesRegex(flow.Hold, "clean merge state"):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(sleep.call_count, 2 if state == "BLOCKED" else 0)
                self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_final_pr_can_change_after_first_clean_state(self):
        for change in ({"headRefOid": MERGED}, {"baseRefOid": MERGED}, {"isDraft": True},
                       {"isDraft": None}, {"mergeStateStatus": "BLOCKED"}):
            def race(path, *args, **kwargs):
                if path == "rules/branches/master" and "review" in self.calls:
                    self.pr.update(change)
                return self.fake(path, *args, **kwargs)

            self.calls.clear()
            self.pr.update(headRefOid=HEAD, baseRefOid=BASE, isDraft=True, mergeStateStatus="BLOCKED")
            with self.subTest(change=change), patch.object(flow, "api", race), self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_rules_and_checks_are_revalidated_after_attestation(self):
        runs = f"commits/{HEAD}/check-runs?per_page=100"
        cases = (
            ("rules/branches/master", [], "Required PR protection"),
            (runs, {"check_runs": [], "total_count": 0}, "Missing required Actions checks"),
            (runs, {"check_runs": [{**self.runs[0], "head_sha": BASE}], "total_count": 1}, "did not pass"),
            (runs, {"check_runs": [{**self.runs[0], "status": "queued"}], "total_count": 1}, "pending"),
            (CURRENT_STATUSES, {"sha": HEAD, "total_count": 1,
                                "statuses": [{"id": 50, "context": "external", "state": "failure"}]},
             "External status"),
            (CURRENT_STATUSES, {"sha": HEAD, "total_count": 0, "statuses": []}, "attestation is missing"),
        )
        for endpoint, replacement, reason in cases:
            def race(path, *args, **kwargs):
                if path == endpoint and "review" in self.calls:
                    return replacement
                return self.fake(path, *args, **kwargs)

            self.calls.clear()
            self.pr["isDraft"] = True
            with self.subTest(reason=reason), patch.object(flow, "api", race), self.assertRaisesRegex(flow.Hold, reason):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_invalid_current_review_blocks_merge(self):
        for change, reason in (({"id": 999}, "superseded"), ({"state": "failure"}, "superseded"),
                               ({"id": True}, "unconfirmed"), ({"state": None}, "unconfirmed")):
            def race(path, *args, **kwargs):
                result = self.fake(path, *args, **kwargs)
                if path == CURRENT_STATUSES and "review" in self.calls:
                    return {**result, "statuses": [{**result["statuses"][0], **change}]}
                return result

            self.calls.clear()
            self.pr["isDraft"] = True
            with self.subTest(change=change), patch.object(flow, "api", race), self.assertRaisesRegex(flow.Hold, reason):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_incomplete_or_duplicate_current_statuses_block_merge(self):
        for defect in ("wrong commit", "duplicate review", "duplicate ID", "count mismatch", "full page"):
            def race(path, *args, **kwargs):
                result = self.fake(path, *args, **kwargs)
                if path != CURRENT_STATUSES or "review" not in self.calls:
                    return result
                if defect == "wrong commit":
                    return {**result, "sha": BASE}
                if defect == "count mismatch":
                    return {**result, "total_count": 2}
                review = result["statuses"][0]
                if defect == "duplicate review":
                    return {**result, "total_count": 2, "statuses": [review, {**review, "id": 99}]}
                if defect == "duplicate ID":
                    return {**result, "total_count": 2, "statuses": [review, {**review, "context": "external"}]}
                others = [{"id": i + 100, "context": f"external-{i}", "state": "success"} for i in range(99)]
                return {**result, "total_count": 100, "statuses": [review, *others]}

            self.calls.clear()
            self.pr["isDraft"] = True
            with self.subTest(defect=defect), patch.object(flow, "api", race), self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_invalid_full_review_proof_withdraws_attestation(self):
        cases = {
            "missing ID": lambda status: [{**status, "id": 99}],
            "duplicate ID": lambda status: [status, {**status, "context": "external"}],
            "wrong context": lambda status: [{**status, "context": "external"}],
            "wrong state": lambda status: [{**status, "state": "failure"}],
            "no creator": lambda status: [{key: value for key, value in status.items() if key != "creator"}],
            "wrong creator": lambda status: [{**status, "creator": {"login": "different-account"}}],
            "superseded during lookup": lambda status: [{**status, "id": 99}, status],
            "potentially truncated": lambda status: [status, *(
                {**status, "id": i + 100, "context": "external"} for i in range(99))],
            "uncertain response": lambda status: {"statuses": [status]},
        }
        for defect, replacement in cases.items():
            def race(path, *args, **kwargs):
                result = self.fake(path, *args, **kwargs)
                if path == FULL_STATUSES and "review" in self.calls:
                    return replacement(result[0])
                return result

            self.calls.clear()
            self.pr["isDraft"] = True
            with self.subTest(defect=defect), patch.object(flow, "api", race), self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_create_status_response_must_confirm_exact_owner_attestation(self):
        for change in ({"id": None}, {"id": True}, {"id": 99}, {"context": "external"},
                       {"context": flow.CONTEXT.upper()}, {"state": "failure"},
                       {"creator": None}, {"creator": {"login": "different-account"}}):
            def race(path, *args, **kwargs):
                result = self.fake(path, *args, **kwargs)
                if kwargs.get("state") == "success":
                    return {**result, **change}
                return result

            self.calls.clear()
            self.pr["isDraft"] = True
            with self.subTest(change=change), patch.object(flow, "api", race), self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_previous_attestation_id_cannot_confirm_new_post(self):
        self.statuses = [{"id": 21, "context": flow.CONTEXT, "state": "success", "creator": {"login": flow.OWNER}}]

        def replay(path, *args, **kwargs):
            if kwargs.get("state") == "success":
                self.calls.append("review")
                self.pr["mergeStateStatus"] = "CLEAN"
                return self.statuses[0]
            return self.fake(path, *args, **kwargs)

        with patch.object(flow, "api", replay), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_protected_history_is_required(self):
        for missing in ("non_fast_forward", "deletion"):
            with self.subTest(missing=missing), self.assertRaises(flow.Hold):
                flow.check_rules([rule for rule in RULES if rule["type"] != missing])

    def test_possible_intervening_master_commit_blocks_before_promotion(self):
        # A competing PR merge, squash or rebase from BASE would be reachable
        # from HEAD. Strict checks alone would no longer exclude that advance.
        for parents in ([BASE], [BASE, "5" * 40]):
            with self.subTest(parents=parents):
                middle = {"sha": "4" * 40, "parents": [{"sha": sha} for sha in parents]}
                self.commits = [middle, {"sha": HEAD, "parents": [{"sha": middle["sha"]}, {"sha": BASE}]}]
                with patch.object(flow, "api", self.fake), self.assertRaises(flow.Hold):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(self.calls, [])

    def test_same_base_recovery_requires_new_review_and_exact_single_commit(self):
        # The original sequence BASE -> first -> HEAD cannot land on BASE.
        first, replacement = "4" * 40, "6" * 40
        self.commits = [{"sha": first, "parents": [{"sha": BASE}]},
                        {"sha": HEAD, "parents": [{"sha": first}]}]
        with patch.object(flow, "api", self.fake), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, [])

        # The same tree published as a separate one-commit PR can land without
        # changing master. It must never inherit the original review record.
        self.commits = [{"sha": replacement, "parents": [{"sha": BASE}]}]
        with patch.object(flow, "api", return_value={"status": "ahead", "merge_base_commit": {"sha": BASE},
                                                   "commits": self.commits, "ahead_by": 1, "total_commits": 1}):
            flow.check_ancestry(BASE, replacement)
        with self.assertRaises(flow.Hold):
            flow.check_record(self.record, 13, replacement, BASE)
        self.assertEqual(self.calls, [])

    def test_incomplete_comparison_blocks_before_promotion(self):
        def truncated(path, *args, **kwargs):
            data = self.fake(path, *args, **kwargs)
            if path.startswith("compare/"):
                data.update(ahead_by=2, total_commits=2)
            return data

        with patch.object(flow, "api", truncated), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, [])

    def test_external_status_change_before_put_withdraws_review(self):
        for context in ("EXTERNAL", "new-context"):
            with self.subTest(context=context):
                self.assert_status_race_held(context)

    def assert_status_race_held(self, context):
        self.pr["isDraft"] = True
        self.calls.clear()
        self.statuses = [{"id": 4, "context": "external", "state": "success"}]

        def race(path, *args, **kwargs):
            data = self.fake(path, *args, **kwargs)
            if path == FULL_STATUSES and "review" in self.calls:
                return [{"id": 6, "context": context, "state": "failure"}, *data]
            return data

        with patch.object(flow, "api", race), self.assertRaises(flow.Hold):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_merge_with_new_base_during_put_is_held(self):
        newer_base = "4" * 40

        def race(path, *args, **kwargs):
            if path == "pulls/12/merge":
                # Simulate an unexpected server result even after the ancestry gate.
                self.master = newer_base
            return self.fake(path, *args, **kwargs)

        with (patch.object(flow, "api", race), patch("builtins.print") as output,
              self.assertRaisesRegex(flow.Hold, "parents differ from the reviewed base and head")):
            flow.deliver(12, HEAD, BASE, self.record, True)
        output.assert_not_called()
        self.assertEqual(self.calls, ["ready", "review", "merge", "hold"])

    def test_invalid_merge_commit_evidence_is_held(self):
        for change in ({"sha": BASE}, {"parents": None}, {"parents": [{"sha": BASE}]},
                       {"parents": [{"sha": HEAD}, {"sha": BASE}]},
                       {"parents": [{"sha": BASE}, {"sha": MERGED}]},
                       {"parents": [{"sha": BASE}, {"sha": HEAD}, {"sha": MERGED}]}):
            def uncertain(path, *args, **kwargs):
                result = self.fake(path, *args, **kwargs)
                return {**result, **change} if path == MERGE_COMMIT else result

            self.pr["isDraft"] = True
            self.calls.clear()
            with self.subTest(change=change):
                with patch.object(flow, "api", uncertain), self.assertRaises(flow.Hold):
                    flow.deliver(12, HEAD, BASE, self.record, True)
                self.assertEqual(self.calls, ["ready", "review", "merge", "hold"])

    def test_unavailable_merge_commit_lookup_withdraws_attestation(self):
        def timeout(path, *args, **kwargs):
            if path == MERGE_COMMIT:
                raise subprocess.TimeoutExpired("fixture", 45)
            return self.fake(path, *args, **kwargs)

        with patch.object(flow, "api", timeout), self.assertRaises(subprocess.TimeoutExpired):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "merge", "hold"])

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

    def test_unavailable_full_status_lookup_withdraws_attestation(self):
        def timeout(path, *args, **kwargs):
            if path == FULL_STATUSES and "review" in self.calls:
                raise subprocess.TimeoutExpired("fixture", 45)
            return self.fake(path, *args, **kwargs)

        with patch.object(flow, "api", timeout), self.assertRaises(subprocess.TimeoutExpired):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "hold"])

    def test_unconfirmed_merge_and_withdrawal_are_held(self):
        def unconfirmed(path, *args, **kwargs):
            result = self.fake(path, *args, **kwargs)
            if path == "pulls/12":
                return {**result, "merge_commit_sha": BASE}
            if kwargs.get("state") == "failure":
                return {**result, "creator": None}
            return result

        with patch.object(flow, "api", unconfirmed), self.assertRaisesRegex(flow.Hold, "confirm review withdrawal"):
            flow.deliver(12, HEAD, BASE, self.record, True)
        self.assertEqual(self.calls, ["ready", "review", "merge", "hold"])

    def test_missing_failed_and_spoofed_ci(self):
        for change in ({"app": {"id": 0}}, {"conclusion": "failure"}, {"status": "queued"},
                       {"name": "unrelated"}, {"head_sha": BASE}):
            self.runs[1] = {**self.runs[0], "name": "session-contract", **change}
            with patch.object(flow, "api", self.fake), self.assertRaises(flow.Hold):
                flow.deliver(12, HEAD, BASE, self.record, True)
            self.assertFalse(self.calls)
        self.runs.pop(1)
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
