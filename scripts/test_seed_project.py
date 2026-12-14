"""Offline regression checks for an interrupted GitHub Projects import."""

import contextlib
import io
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
            seed.ensure_membership(self.issue)
        cli.assert_not_called()

    def test_race_rechecks_exact_url_and_sets_only_blank_status(self):
        duplicate = subprocess.CalledProcessError(
            1, "gh", stderr="GraphQL: Content already exists in this project (addProjectV2ItemById)")
        other = {"content": {"url": self.issue["url"] + "0"}, "status": "Done"}
        with patch.object(seed, "project_items", side_effect=[[], [other], [self.item]]), \
                patch.object(seed.time, "sleep"), \
                patch.object(subprocess, "check_output", side_effect=[duplicate, ""]) as cli:
            seed.ensure_membership(self.issue)
        commands = [call.args[0] for call in cli.call_args_list]
        self.assertEqual([cmd[2] for cmd in commands], ["item-add", "item-edit"])
        self.assertEqual(commands[-1][-4:], ["--field", "Status", "--value", "Todo"])

    def test_unrelated_failure_stops(self):
        denied = subprocess.CalledProcessError(1, "gh", stderr="Access denied")
        with patch.object(seed, "project_items", return_value=[]), \
                patch.object(subprocess, "check_output", side_effect=denied) as cli, \
                contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            seed.ensure_membership(self.issue)
        self.assertEqual(cli.call_count, 1)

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
