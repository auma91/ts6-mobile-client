"""Offline regression checks for an interrupted GitHub Projects import."""

import contextlib
import io
import json
import subprocess
import unittest
from unittest.mock import patch

from scripts import seed_project as seed


class ProjectImportTests(unittest.TestCase):
    def setUp(self):
        self.issue = {"url": "https://github.com/auma91/ts6-mobile-client/issues/12", "state": "OPEN"}
        self.item = {"content": {"url": self.issue["url"]}}

    def test_auto_added_issue_keeps_existing_status(self):
        with patch.object(seed, "project_items", return_value=[dict(self.item, status="In Progress")]), \
                patch.object(seed, "gh") as cli:
            seed.ensure_membership([self.issue])
        cli.assert_not_called()

    def test_race_rechecks_exact_url_and_sets_only_blank_status(self):
        duplicate = subprocess.CalledProcessError(
            1, "gh", stderr="GraphQL: Content already exists in this project (addProjectV2ItemById)")
        other = {"content": {"url": self.issue["url"] + "0"}, "status": "Done"}
        with patch.object(seed, "project_items", side_effect=[[], [other], [self.item]]), \
                patch.object(seed.time, "sleep"), \
                patch.object(subprocess, "check_output", side_effect=[duplicate, ""]) as cli:
            seed.ensure_membership([self.issue])
        commands = [call.args[0] for call in cli.call_args_list]
        self.assertEqual([cmd[2] for cmd in commands], ["item-add", "item-edit"])
        self.assertEqual(commands[-1][-4:], ["--field", "Status", "--value", "Todo"])

    def test_unrelated_failure_stops(self):
        denied = subprocess.CalledProcessError(1, "gh", stderr="Access denied")
        with patch.object(seed, "project_items", return_value=[]), \
                patch.object(subprocess, "check_output", side_effect=denied) as cli, \
                contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            seed.ensure_membership([self.issue])
        self.assertEqual(cli.call_count, 1)

    def test_waits_for_graphql_reset_and_rechecks_before_proceeding(self):
        exhausted = {"resources": {"core": {"remaining": 2500}, "graphql": {"remaining": 0, "reset": 1100}}}
        ready = {"resources": {"core": {"remaining": 2500}, "graphql": {"remaining": 5000}}}
        with patch.object(seed, "gh", side_effect=[exhausted, ready]) as cli, \
                patch.object(seed.time, "time", return_value=1000), \
                patch.object(seed.time, "sleep") as sleep, contextlib.redirect_stdout(io.StringIO()):
            seed.wait_for_quota()
        sleep.assert_called_once_with(105)
        self.assertEqual([c.args for c in cli.call_args_list], [("api", "rate_limit")] * 2)

    def test_graphql_rejection_refreshes_inventory_after_reset(self):
        quota = json.dumps({"resources": {"core": {"remaining": 3000},
                                          "graphql": {"remaining": 1, "reset": 1100}}})
        repo = json.dumps({"nameWithOwner": seed.REPO, "hasIssuesEnabled": True})
        limited = subprocess.CalledProcessError(1, "gh", stderr="gh: API rate limit exceeded for user ID 1.")
        responses = [quota, repo, limited, quota, quota, repo, json.dumps(self.page([], 0)),
                     "[]", "[[]]"]
        with patch.object(seed.sys, "argv", ["seed_project.py", "--inspect"]), \
                patch.object(subprocess, "check_output", side_effect=responses) as cli, \
                patch.object(seed.time, "time", return_value=1000), patch.object(seed.time, "sleep") as sleep, \
                contextlib.redirect_stdout(io.StringIO()):
            seed.main()
        sleep.assert_called_once_with(105)
        self.assertEqual([c.args[0][1:3] for c in cli.call_args_list],
                         [["api", "rate_limit"], ["repo", "view"], ["api", "graphql"],
                          ["api", "rate_limit"], ["api", "rate_limit"], ["repo", "view"],
                          ["api", "graphql"], ["issue", "list"], ["api", "--paginate"]])

    @staticmethod
    def page(nodes, count, cursor=None):
        project = {"url": "https://github.com/users/auma91/projects/4", "closed": False,
                   "field": {"options": [{"name": "Todo"}]},
                   "items": {"totalCount": count, "nodes": nodes,
                             "pageInfo": {"hasNextPage": bool(cursor), "endCursor": cursor}}}
        return {"data": {"user": {"projectV2": project}}}

    def test_project_query_keeps_titles_status_and_url_across_pages(self):
        issue = {"id": "issue", "content": {"title": "Check", "url": self.issue["url"]},
                 "status": {"name": "In Progress"}}
        draft = {"id": "draft", "content": {"title": "Draft"}, "status": None}
        with patch.object(seed, "gh", side_effect=[self.page([issue], 2, "next"), self.page([draft], 2)]) as cli:
            items = seed.project_items()
        self.assertEqual(cli.call_args.args[-1], "after=next")
        self.assertEqual(seed.item_url(items[0]), self.issue["url"])
        self.assertEqual(items[0]["status"], "In Progress")
        self.assertEqual(items[1]["title"], "Draft")
        self.assertIsNone(items[1]["status"])

    def test_quota_error_during_write_does_not_replay_after_inventory_change(self):
        with patch.object(seed.sys, "argv", ["seed_project.py", "--resume", "original"]), \
                patch.object(seed, "gh", return_value={"nameWithOwner": seed.REPO, "hasIssuesEnabled": True}), \
                patch.object(seed, "wait_for_quota"), \
                patch.object(seed, "inventory", side_effect=[({}, {}, {}, "original"), ({}, {}, {}, "changed")]), \
                patch.object(seed, "publish", side_effect=seed.GraphQLQuotaExceeded("issue create")) as publish, \
                contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(SystemExit, "Inventory changed"):
            seed.main()
        publish.assert_called_once()

    def test_batch_reads_once_for_auto_added_issues(self):
        issues = [dict(self.issue, url=self.issue["url"] + str(i)) for i in range(28)]
        items = [dict(content={"url": i["url"]}, status="Todo") for i in issues]
        with patch.object(seed, "project_items", return_value=items) as read, patch.object(seed, "gh") as cli:
            seed.ensure_membership(issues)
        read.assert_called_once_with()
        cli.assert_not_called()

    def test_read_only_verification_reports_missing_issues(self):
        with patch.object(seed, "inventory", return_value=({}, {}, {}, "")), \
                patch.object(seed, "gh") as cli, self.assertRaisesRegex(SystemExit, "Missing planned issues"):
            seed.verify(seed.load_plan())
        cli.assert_not_called()

    def test_resume_only_excludes_verified_import_rows(self):
        plan = seed.load_plan()
        items, issues, milestones = [], [], []
        views = {
            ("repo", "view"): {"nameWithOwner": seed.REPO, "hasIssuesEnabled": True},
            ("project", "view"): {"url": "https://github.com/users/auma91/projects/4", "closed": False},
            ("project", "field-list"): {"fields": [{"name": "Status", "options": [{"name": "Todo"}]}]},
            ("issue", "list"): issues,
            ("api", "--paginate"): [milestones],
        }
        with patch.object(seed, "gh", side_effect=lambda *args: views[args[:2]]), \
                patch.object(seed, "project_items", return_value=items), contextlib.redirect_stdout(io.StringIO()):
            original = seed.inventory(plan)[-1]
            title = plan["W"]["title"]
            issues.append(dict(self.issue, number=12, title=title, body=seed.marker("W"),
                               milestone={"title": title}, blockedBy={"nodes": [], "totalCount": 0}))
            items.append(dict(self.item, title=title, id="imported", status="Done"))
            milestones.append({"title": title, "state": "open"})
            self.assertEqual(seed.inventory(plan, resume=True)[-1], original)
            items.append({"title": "Unrelated draft", "id": "draft"})
            self.assertNotEqual(seed.inventory(plan, resume=True)[-1], original)
            issues[0]["parent"] = {"number": 1}
            with self.assertRaisesRegex(SystemExit, "parent and blockers"):
                seed.inventory(plan, resume=True)
