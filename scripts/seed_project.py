"""One-time GitHub seed. Offline by default. Retire with baseline.json after verification."""

import argparse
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


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def gh(*args, raw=False):
    try:
        output = subprocess.check_output([GH, *args], cwd=ROOT, text=True, encoding="utf-8",
                                         stderr=subprocess.PIPE)
    except subprocess.CalledProcessError as error:
        message = error.stderr or ""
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


def project_items():
    items = gh("project", "item-list", *PROJECT, "--limit", "1000", "--format", "json")
    require(items["totalCount"] == len(items["items"]), "Project result truncated")
    return items["items"]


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


def ensure_membership(issue):
    url = issue["url"]
    for attempt, delay in enumerate((0, 0, 1, 2, 4)):
        if delay:
            time.sleep(delay)
        item = next((i for i in project_items() if item_url(i) == url), None)
        if item is not None and item.get("status"):
            return
        require(issue["state"] == "OPEN", f"Review closed issue {url}")
        if item is not None:
            gh("project", "item-edit", *PROJECT, "--url", url, "--field", "Status",
               "--value", "Todo", raw=True)
            return
        if attempt == 0:
            gh("project", "item-add", *PROJECT, "--url", url, "--format", "json")
    raise SystemExit(f"Could not verify project membership for {url}. Inspect before retry.")


def inventory(plan, *, resume=False):
    repo = gh("repo", "view", REPO, "--json", "nameWithOwner,hasIssuesEnabled,viewerPermission")
    require(repo["nameWithOwner"] == REPO and repo["hasIssuesEnabled"], "Check repository")
    project = gh("project", "view", *PROJECT, "--format", "json")
    require(project["url"].rstrip("/") == "https://github.com/users/auma91/projects/4"
            and not project["closed"], "Check project")
    fields = gh("project", "field-list", *PROJECT, "--limit", "100", "--format", "json")
    require(any(f["name"] == "Status" and any(o["name"] == "Todo" for o in f.get("options", []))
                for f in fields["fields"]), "Missing Todo status")
    items = project_items()
    issues = gh("issue", "list", "-R", REPO, "--state", "all", "-L", "1000", "--json", FIELDS)
    require(len(issues) < 1000, "Issue list may be truncated")
    milestones = gh("api", "--paginate", "--slurp", f"repos/{REPO}/milestones?state=all&per_page=100")
    milestones = {m["title"]: m["state"] for page in milestones for m in page}
    known = {}
    titles = {r["title"].casefold() for r in plan.values()}
    for issue in issues:
        keys = [k for k in plan if marker(k) in (issue["body"] or "")]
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
        print(item["id"], item.get("title"))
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


def publish(plan, known, milestones):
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
        else:
            url = known[key]["url"]
        current = gh("issue", "view", url, "--json", FIELDS)
        require(current["url"] == url and marker(key) in current["body"] and current["title"] == row["title"], url)
        known[key] = current
        validate_links(plan, known)
        ensure_membership(current)
        print(key, url)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--inspect", action="store_true", help="Read remote inventory for duplicate review")
    modes.add_argument("--publish", metavar="DIGEST", help="Create public issues after approval and review")
    modes.add_argument("--resume", metavar="ORIGINAL_DIGEST", help="Continue a partial import against the original inventory")
    args = parser.parse_args()
    plan = load_plan()
    for key, row in plan.items():
        print(key, row["title"], "|", row["owner"], "| after", *row["depends"])
    if args.inspect or args.publish or args.resume:
        known, _, milestones, digest = inventory(plan, resume=bool(args.resume))
        if args.inspect:
            print("Review existing scopes for overlap. Inventory digest", digest)
        else:
            require((args.resume or args.publish) == digest, "Inventory changed. Inspect again.")
            publish(plan, known, milestones)
            verified, board, _, _ = inventory(plan)
            validate_links(plan, verified)
            require(verified.keys() == plan.keys() and all(
                    board.get(i["url"]) in ("Todo", "In Progress", "Done") for i in verified.values()),
                    "Incomplete board. Inspect and reconcile before resuming.")
            print("Verified issues, relationships, milestones and project status.")


if __name__ == "__main__":
    main()
