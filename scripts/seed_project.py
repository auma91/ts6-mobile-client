"""One-time GitHub seed. Offline by default. Retire with baseline.json after verification."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
GH = shutil.which("gh") or str(ROOT / ".tools/bin/gh.exe")
REPO = "auma91/ts6-mobile-client"
PROJECT = ("4", "--owner", "auma91")
FIELDS = "number,title,body,url,state,parent,blockedBy,milestone"
# gh project item-list fetches every item's first 100 field values. Only Status
# and the content identity are needed to match the reviewed inventory.
BOARD_QUERY = """
query Board($after: String) {
  user(login: "auma91") {
    projectV2(number: 4) {
      url
      closed
      field(name: "Status") {
        ... on ProjectV2SingleSelectField { options { name } }
      }
      items(first: 50, after: $after) {
        totalCount
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          content {
            ... on Issue { title url }
            ... on PullRequest { title url }
            ... on DraftIssue { title }
          }
          status: fieldValueByName(name: "Status") {
            ... on ProjectV2ItemFieldSingleSelectValue { name }
          }
        }
      }
    }
  }
}
"""


class GraphQLQuotaExceeded(Exception):
    """The initial quota check can become stale during a multi-call import."""


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def gh(*args, raw=False):
    try:
        output = subprocess.check_output([GH, *args], cwd=ROOT, text=True, encoding="utf-8",
                                         stderr=subprocess.PIPE)
    except subprocess.CalledProcessError as error:
        message = error.stderr or ""
        if ("api rate limit exceeded" in message.lower()
                and ("graphql" in message.lower() or args[:2] == ("api", "graphql"))):
            raise GraphQLQuotaExceeded(" ".join(args[:2])) from error
        if (args[:2] == ("project", "item-add")
                and "Content already exists in this project" in message
                and "addProjectV2ItemById" in message):
            # A project workflow may have won the race. The caller must confirm the issue URL.
            return None
        print(message, file=sys.stderr)
        raise SystemExit(f"GitHub command failed ({' '.join(args[:2])}). Inspect before retry.") from error
    except OSError as error:
        raise SystemExit(f"GitHub command failed ({' '.join(args[:2])}). Inspect before retry.") from error
    return output.strip() if raw else json.loads(output)


def load_plan():
    rows = json.loads(Path(__file__).with_name("baseline.json").read_text(encoding="utf-8"))
    seen = {}
    for row in rows:
        key = row["id"]
        require(key and key not in seen, f"Duplicate key {key}")
        require(all(row[f].strip() for f in ("title", "owner", "scope", "accept")), key)
        require(all(d in seen for d in row["depends"]), f"Ordering or cycle at {key}")
        if "parent" in row:
            require(row["parent"] in seen and "parent" not in seen[row["parent"]], key)
        seen[key] = row
    require(len({r["title"].casefold() for r in rows}) == len(rows), "Duplicate title")
    require([r["id"] for r in rows if "parent" not in r] == ["W", "H", "M"], "Milestones")
    return seen


def marker(key):
    return f"<!-- ts6-baseline-v1:{key} -->"


def wait_for_quota(*, rejected=False):
    """After a primary GraphQL rejection, honor reset even if REST still reports points."""
    for attempt in range(2):
        limits = gh("api", "rate_limit")["resources"]
        empty = [limits[resource] for resource in ("graphql", "core")
                 if limits[resource]["remaining"] == 0
                 or (resource == "graphql" and rejected and attempt == 0)]
        if not empty:
            return
        reset = max(bucket["reset"] for bucket in empty)
        when = datetime.fromtimestamp(reset, timezone.utc).astimezone().isoformat(timespec="seconds")
        require(not attempt, f"GitHub quota still exhausted. Next reported reset {when}.")
        print(f"GitHub quota exhausted. Waiting until just after {when}. "
              "Leave this window open or press Ctrl+C to stop.", flush=True)
        time.sleep(max(5, reset - time.time() + 5))


def project_items():
    items = []
    cursor = None
    while True:
        params = ["-f", f"after={cursor}"] if cursor else []
        response = gh("api", "graphql", "-f", f"query={BOARD_QUERY}", *params)
        require(not response.get("errors"), "Project query returned errors. Check GitHub access.")
        project = ((response.get("data") or {}).get("user") or {}).get("projectV2")
        require(project and project["url"].rstrip("/") == "https://github.com/users/auma91/projects/4"
                and not project["closed"], "Check project")
        options = (project.get("field") or {}).get("options", [])
        require(any(o["name"] == "Todo" for o in options), "Missing Todo status")
        page = project["items"]
        for node in page["nodes"]:
            content = node.get("content") or {}
            items.append({"id": node["id"], "content": content, "title": content.get("title"),
                          "status": (node.get("status") or {}).get("name")})
        info = page["pageInfo"]
        if not info["hasNextPage"]:
            require(page["totalCount"] == len({i["id"] for i in items}) == len(items),
                    "Project result truncated or changed during pagination")
            return items
        require(info["endCursor"] and info["endCursor"] != cursor, "Project pagination stalled")
        cursor = info["endCursor"]


def item_url(item):
    return (item.get("content") or {}).get("url")


def validate_links(plan, known):
    for key, issue in known.items():
        row = plan[key]
        url = issue["url"]
        group = plan[row.get("parent", key)]
        require((issue.get("milestone") or {}).get("title") == group["title"],
                f"Review milestone on {url}")
        require(("parent" not in row or row["parent"] in known)
                and all(dep in known for dep in row["depends"]), f"Missing prerequisites for {url}")
        parent = known[row["parent"]]["number"] if "parent" in row else None
        deps = {known[k]["number"] for k in row["depends"]}
        links = issue["blockedBy"]
        require((issue.get("parent") or {}).get("number") == parent
                and links["totalCount"] == len(links["nodes"])
                and deps == {i["number"] for i in links["nodes"]},
                f"Reconcile parent and blockers on {url} before retry")


def ensure_membership(issues):
    """Reconcile one batch after creation, including any workflow-added items."""
    pending = {i["url"]: i for i in issues}
    if not pending:
        return
    for attempt, delay in enumerate((0, 1, 3, 6)):
        if delay:
            time.sleep(delay)
        board = {item_url(i): i.get("status") for i in project_items()}
        for url, issue in list(pending.items()):
            if url not in board:
                if attempt == 0:
                    require(issue["state"] == "OPEN", f"Review closed issue {url}")
                    gh("project", "item-add", *PROJECT, "--url", url, "--format", "json")
                continue
            if not board[url]:
                require(issue["state"] == "OPEN", f"Review closed issue {url}")
                gh("project", "item-edit", *PROJECT, "--url", url, "--field", "Status",
                   "--value", "Todo", raw=True)
            del pending[url]
        if not pending:
            return
    raise SystemExit(f"Missing project membership for {', '.join(pending)}. Inspect before retry.")


def inventory(plan, *, resume=False, report=False):
    items = project_items()
    issues = gh("issue", "list", "-R", REPO, "--state", "all", "-L", "50", "--json", FIELDS)
    if len(issues) == 50:
        issues = gh("issue", "list", "-R", REPO, "--state", "all", "-L", "1000", "--json", FIELDS)
    require(len(issues) < 1000, "Issue list may be truncated")
    milestones = gh("api", "--paginate", "--slurp", f"repos/{REPO}/milestones?state=all&per_page=100")
    milestones = {m["title"]: m["state"] for page in milestones for m in page}
    known = {}
    titles = {r["title"].casefold() for r in plan.values()}
    for issue in issues:
        keys = [k for k in plan if marker(k) in (issue["body"] or "")]
        if not report:
            print(issue["url"], issue["title"])
        if keys:
            key = keys[0]
            require(len(keys) == 1 and key not in known and issue["title"] == plan[key]["title"],
                    f"Resolve seed conflict at {issue['url']}")
            known[key] = issue
        else:
            require(issue["title"].casefold() not in titles, f"Reconcile existing {issue['url']}")
    board = {}
    for item in items:
        url = item_url(item)
        if url:
            board[url] = item.get("status")
        if (item.get("title") or "").casefold() in titles:
            require(any(i["url"] == url for i in known.values()), "Reconcile board duplicate")
        if not report:
            print(item["id"], item.get("title"))
    if report:
        print(f"GitHub CLI inventory for {REPO} ({len(issues)} issues)")
        for issue in sorted(issues, key=lambda row: row["number"]):
            status = board.get(issue["url"]) or "No board status"
            print(f"#{issue['number']:<3} {issue['state']:<6} {status:<16} {issue['title']}")
    # Reconstruct the reviewed inventory by excluding only this import's marked rows.
    owned = set()
    created_milestones = set()
    if resume:
        require(known, "No marked issues found. Inspect before publishing.")
        validate_links(plan, known)
        for key, issue in known.items():
            title = plan[plan[key].get("parent", key)]["title"]
            require(milestones.get(title) == "open", f"Review milestone on {issue['url']}")
            owned.add(issue["url"])
            created_milestones.add(title)
    data = [plan, sorted((i["number"], i["title"], i["state"]) for i in issues if i["url"] not in owned),
            sorted((i["id"], i.get("title"), i.get("status")) for i in items if item_url(i) not in owned),
            {k: v for k, v in milestones.items() if k not in created_milestones}]
    digest = hashlib.sha256(json.dumps(data, sort_keys=True).encode()).hexdigest()[:16]
    return known, board, milestones, digest


def publish(plan, known, board, milestones):
    validate_links(plan, known)
    for key, row in plan.items():
        group = plan[row.get("parent", key)]
        milestone = group["title"]
        if milestone not in milestones:
            gh("api", f"repos/{REPO}/milestones", "-f", f"title={milestone}",
               "-f", "description=" + group["accept"])
            milestones[milestone] = "open"
        require(milestones[milestone] == "open", f"Review milestone {milestone}")
        deps = [known[k]["number"] for k in row["depends"]]
        parent = known[row["parent"]]["number"] if "parent" in row else None
        if key not in known:
            body = (f"{marker(key)}\n## Outcome\n{row['title']}\n\n"
                    f"Owner role — {row['owner']}\n\nBoundary — {row['scope']}\n\n"
                    f"## Acceptance\n{row['accept']}\n\n"
                    "Link the reviewed PR or decision, commit, exact checks, results and sanitized "
                    "evidence. Apply docs/verification.md. Mark Done only after verification and any required merge.")
            args = ["issue", "create", "-R", REPO, "--title", row["title"], "--milestone",
                    milestone, "--body", body]
            if parent:
                args.extend(["--parent", str(parent)])
            if deps:
                args.extend(["--blocked-by", ",".join(map(str, deps))])
            url = gh(*args, raw=True).splitlines()[-1]
            require(url.startswith(f"https://github.com/{REPO}/issues/"), "Unexpected issue URL")
            current = gh("issue", "view", url, "--json", FIELDS)
            require(current["url"] == url and marker(key) in current["body"] and current["title"] == row["title"], url)
            known[key] = current
            validate_links(plan, known)
            print("Created", key, url, flush=True)
    ensure_membership(i for i in known.values() if not board.get(i["url"]))


def verify(plan):
    verified, board, milestones, _ = inventory(plan, report=True)
    missing = [row["title"] for key, row in plan.items() if key not in verified]
    require(not missing, f"Missing planned issues: {', '.join(missing)}")
    validate_links(plan, verified)
    groups = [row["title"] for row in plan.values() if "parent" not in row]
    require(all(name in milestones for name in groups), "Missing milestone.")
    for issue in verified.values():
        status = board.get(issue["url"])
        require(status in ("Todo", "In Progress", "Done"), f"Check board status for {issue['url']}")
        require((status == "Done") == (issue["state"] == "CLOSED"),
                f"Review issue state and project status for {issue['url']}")
    children = sum(bool(i.get("parent")) for i in verified.values())
    blockers = sum(i["blockedBy"]["totalCount"] for i in verified.values())
    print(f"Import verified. {len(verified)}/{len(plan)} planned issues on the board, "
          f"{len(groups)} milestones, {children} sub-issues, {blockers} blocker links.")


def sync(plan, args):
    repo = gh("repo", "view", REPO, "--json", "nameWithOwner,hasIssuesEnabled,viewerPermission")
    require(repo["nameWithOwner"] == REPO and repo["hasIssuesEnabled"], "Check repository")
    if args.verify:
        verify(plan)
        return
    known, board, milestones, digest = inventory(plan, resume=bool(args.resume))
    if args.inspect:
        print("Review existing scopes for overlap. Inventory digest", digest)
        return
    require((args.resume or args.publish) == digest, "Inventory changed. Inspect again.")
    publish(plan, known, board, milestones)
    verify(plan)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--inspect", action="store_true", help="Read remote inventory for duplicate review")
    modes.add_argument("--verify", action="store_true", help="List all GitHub issues and verify the import without writes")
    modes.add_argument("--publish", metavar="DIGEST", help="Create public issues after approval and review")
    modes.add_argument("--resume", metavar="ORIGINAL_DIGEST", help="Continue a partial import against the original inventory")
    args = parser.parse_args()
    plan = load_plan()
    if not (args.inspect or args.publish or args.resume or args.verify):
        for key, row in plan.items():
            print(key, row["title"], "|", row["owner"], "| after", *row["depends"])
        return
    for attempt in range(2):
        wait_for_quota(rejected=bool(attempt))
        try:
            sync(plan, args)
            return
        except GraphQLQuotaExceeded as error:
            require(not attempt, f"GitHub still rate-limited {error}. Stop and inspect before retry.")
            print(f"GitHub rate-limited {error}. Checking reset time before refreshing inventory.", flush=True)
            # Never repeat an individual write. Re-read the board, markers and
            # relationships and revalidate the reviewed digest before continuing.


if __name__ == "__main__":
    main()
