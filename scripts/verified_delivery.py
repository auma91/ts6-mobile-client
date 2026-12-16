"""Coordinator-only GitHub delivery. Read-only unless --land is given.

Run a reviewed copy, never a script taken from a PR under evaluation.
See docs/delivery.md for independent review evidence and escalation boundaries.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import time

REPO = "auma91/ts6-mobile-client"
OWNER = "auma91"
CONTEXT = "ts6/independent-review"
REVIEW_STATES = ("error", "failure", "pending", "success")
ACTIONS = 15368
OID = re.compile("[0-9a-f]{40}")
QUERY = """query($n:Int!) {
  repository(owner:"auma91", name:"ts6-mobile-client") {
    pullRequest(number:$n) {
      id state isDraft headRefOid baseRefOid baseRefName headRefName additions changedFiles
      author {login} headRepository {nameWithOwner} mergeable mergeStateStatus reviewDecision
      autoMergeRequest {enabledAt}
      reviewThreads(first:100) {nodes {isResolved} pageInfo {hasNextPage}}
      latestReviews(first:100) {nodes {state} pageInfo {hasNextPage}}
      reviewRequests(first:1) {totalCount}
    }
  }
}"""


class Hold(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Hold(reason)


def api(path, method="GET", **data):
    endpoint = path if path == "graphql" or (method == "GET" and path == "user") else f"repos/{REPO}/{path}"
    cmd = ["gh", "api", "--hostname", "github.com", "--method", method, endpoint]
    if data:
        cmd += ["--input", "-"]
    result = subprocess.run(cmd, input=json.dumps(data) if data else None, capture_output=True,
                            text=True, encoding="utf-8", timeout=45)
    require(result.returncode == 0, f"GitHub {method} {path} failed. Recheck live state before retry.")
    value = json.loads(result.stdout)
    require(not isinstance(value, dict) or not value.get("errors"), "GitHub returned partial data")
    return value


def pull(number):
    return api("graphql", "POST", query=QUERY, variables={"n": number})["data"]["repository"]["pullRequest"]


def check_pr(pr, head, base, record=None):
    require(pr["state"] == "OPEN" and pr["baseRefName"] == "master", "Expected open PR to master")
    require(pr["headRefOid"] == head and pr["baseRefOid"] == base, "Revision changed")
    check_size(pr, record)
    require(pr["author"]["login"] == OWNER and pr["headRepository"]["nameWithOwner"] == REPO
            and pr["headRefName"].startswith("codex/"), "Only project-owned codex branches")
    require(pr["mergeable"] == "MERGEABLE" and not pr["autoMergeRequest"], "Conflict, unknown or already queued")
    require(pr["reviewDecision"] in (None, "APPROVED") and pr["reviewRequests"]["totalCount"] == 0,
            "Review still requested or changes required")
    for key in ("reviewThreads", "latestReviews"):
        require(not pr[key]["pageInfo"]["hasNextPage"], "Review list incomplete")
    require(all(t["isResolved"] for t in pr["reviewThreads"]["nodes"]), "Unresolved conversation")
    require(all(r["state"] != "CHANGES_REQUESTED" for r in pr["latestReviews"]["nodes"]),
            "Requested changes remain")


def check_rules(rules):
    require(any(rule["type"] == "pull_request" and rule["parameters"]["required_review_thread_resolution"]
                for rule in rules), "Required PR protection missing")
    require({"deletion", "non_fast_forward"} <= {rule["type"] for rule in rules},
            "Missing master deletion or history protection")
    strict_checks = set()
    for rule in rules:
        if rule["type"] != "required_status_checks":
            continue
        parameters = rule["parameters"]
        for item in parameters["required_status_checks"]:
            context, integration = item["context"], item.get("integration_id")
            if context.casefold() == CONTEXT:
                require(context == CONTEXT and integration is None, "Unexpected required review check context or app")
            if parameters["strict_required_status_checks_policy"] is True:
                strict_checks.add((context, integration))
    require({("repository-setup", ACTIONS), (CONTEXT, None)} <= strict_checks,
            "Required checks or strict up-to-date policy missing")


def check_runs(runs, head, required):
    require(runs["total_count"] == len(runs["check_runs"]), "Incomplete check list")
    passed = set()
    for run in runs["check_runs"]:
        require(run["head_sha"] == head and run["status"] == "completed"
                and run["conclusion"] == "success", "A check is pending or did not pass")
        require(run["name"].casefold() != CONTEXT, "Unexpected duplicate review check")
        if run["app"]["id"] == ACTIONS:
            passed.add(run["name"])
    require(required <= passed, "Missing required Actions checks: " + ", ".join(sorted(required - passed)))


def confirm_review_status(status, state):
    require(isinstance(status, dict) and type(status.get("id")) is int and status["id"] > 0
            and status.get("context") == CONTEXT and state in REVIEW_STATES and status.get("state") == state,
            "Review attestation unconfirmed")
    creator = status.get("creator")
    require(isinstance(creator, dict) and creator.get("login") == OWNER, "Unexpected review publisher")
    return status["id"]


def check_statuses(head, review_id):
    combined = api(f"commits/{head}/status?per_page=100")
    require(isinstance(combined, dict) and combined.get("sha") == head, "Current status commit unconfirmed")
    current = combined.get("statuses")
    total = combined.get("total_count")
    require(isinstance(current, list) and type(total) is int and total == len(current) < 100,
            "Incomplete current status list")
    review = None
    seen_ids = set()
    for status in current:
        require(isinstance(status, dict) and type(status.get("id")) is int and status["id"] > 0
                and nonempty(status.get("context")), "Current status unconfirmed")
        require(status["id"] not in seen_ids, "Duplicate current status ID")
        seen_ids.add(status["id"])
        if status["context"].casefold() == CONTEXT:
            require(status["context"] == CONTEXT, "Unexpected review context spelling")
            require(review is None, "Duplicate current review attestation")
            review = status
        else:
            require(status.get("state") == "success", "External status is pending or failed")
    # GitHub groups combined statuses by context without regard to case. The
    # full history is newest first and exposes hidden spellings and publishers.
    history = api(f"commits/{head}/statuses?per_page=100")
    require(isinstance(history, list) and len(history) < 100, "Incomplete full status list")
    require(all(isinstance(status, dict) and type(status.get("id")) is int and status["id"] > 0
                and nonempty(status.get("context")) for status in history), "Unconfirmed full status list")
    # The second response can be newer than the combined view. Require the
    # newest entry for every external context to agree, including new contexts.
    external = {}
    for status in current:
        key = status["context"].casefold()
        if key != CONTEXT:
            require(key not in external, "Duplicate external status")
            external[key] = (status["id"], status["state"])
    latest = {}
    for status in history:
        key = status["context"].casefold()
        if key != CONTEXT:
            latest.setdefault(key, (status["id"], status.get("state")))
    require(external == latest, "External statuses changed during verification")
    reviews = [status for status in history if status["context"].casefold() == CONTEXT]
    for status in reviews:
        require(status["context"] == CONTEXT, "Unexpected review context spelling in status history")
        confirm_review_status(status, status.get("state"))
    if review is None:
        require(review_id is None and not reviews, "Current review attestation is missing")
        return None

    status_id, state = review["id"], review.get("state")
    require(state in REVIEW_STATES, "Current review attestation unconfirmed")
    require(review_id is None or (status_id == review_id and state == "success"),
            "Current review attestation was superseded")
    matches = [status for status in history if status["id"] == status_id]
    require(len(matches) == 1, "Full review attestation is missing or duplicated")
    require(reviews and matches[0] is reviews[0] and reviews[0]["state"] == state,
            "Full review attestation does not match the current review")
    return status_id


def nonempty(value):
    return isinstance(value, str) and bool(value.strip())


def check_record(record, number, head, base):
    require(record["repo"] == REPO and record["pr"] == number and record["head"] == head
            and record["base"] == base, "Evidence is for another change")
    require(record["scope"] in ("routine", "owner-approved"), "Owner decision required")
    if record["scope"] == "owner-approved":
        require(nonempty(record["owner_decision"]), "Missing owner decision")
    require(record["blockers"] == [] and record["approved"] is True, "Unresolved product or safety gate")
    require(all(nonempty(record[key]) for key in ("acceptance", "verification", "privacy")),
            "Missing acceptance, test or privacy evidence")
    require(isinstance(record["implementation"], list) and record["implementation"]
            and all(nonempty(i) for i in record["implementation"]), "Missing implementer identities")
    people = {i.strip().casefold() for i in record["implementation"]}
    reports = set()
    reviews = record["reviews"]
    # Existing pairs remain valid only when both reports pass.
    require(isinstance(reviews, list) and reviews, "An independent Sol review is required")
    for review in reviews:
        reviewer = review["worker"].strip().casefold()
        require(reviewer and reviewer not in people, "Duplicate reviewer or self-review")
        people.add(reviewer)
        require(review["head"] == head and review["base"] == base and review["result"] == "PASS"
                and review["findings"] == [], "Stale or incomplete review")
        require(review["model"] == "gpt-6.2-sol" and review["effort"] == "high"
                and review["guard_verified"] is True, "Unverified reviewer routing")
        require(nonempty(review["report"]), "Missing independent report")
        reports.add(hashlib.sha256(review["report"].strip().encode()).hexdigest())
    require(len(reports) == len(reviews), "Duplicate report")
    return hashlib.sha256(json.dumps(record, sort_keys=True).encode()).hexdigest()


def check_size(pr, record):
    # GitHub counts the entire reviewed diff, including fixtures and tests.
    lines, files = pr.get("additions"), pr.get("changedFiles")
    require(type(lines) is int and lines >= 0 and type(files) is int and files >= 0,
            "PR size unavailable")
    if lines > 500 or files > 12:
        require(record is not None and any(nonempty(r.get("keep_together")) for r in record["reviews"]),
                f"Split this change (+{lines} lines, {files} files) or include the existing "
                "independent reviewer's keep_together reason for this revision.")


def check_base(base):
    require(api("git/ref/heads/master")["object"]["sha"] == base,
            "master changed. Refresh the branch and repeat review.")


def check_ancestry(base, head):
    # GitHub pins only the head at PUT. Strict checks reject a new master
    # outside this ancestry. A competing protected PR merge, squash or rebase
    # into master would start with a commit whose first parent is the old tip.
    # Reject even an intermediate commit that could be such an advance.
    comparison = api(f"compare/{base}...{head}?per_page=100")
    require(comparison["status"] == "ahead" and comparison["merge_base_commit"]["sha"] == base,
            "Refresh from master and repeat verification")
    commits = comparison.get("commits")
    require(isinstance(commits, list) and 0 < len(commits) <= 100
            and len(commits) == comparison.get("ahead_by") == comparison.get("total_commits"),
            "Incomplete comparison. Verify a smaller change.")
    seen = set()
    linked = False
    for commit in commits:
        sha, parents = commit.get("sha"), commit.get("parents")
        require(isinstance(sha, str) and OID.fullmatch(sha) and sha not in seen and sha != base
                and isinstance(parents, list) and parents
                and all(isinstance(p, dict) and OID.fullmatch(p.get("sha", "")) for p in parents),
                "Unconfirmed comparison history")
        seen.add(sha)
        require(sha == head or parents[0]["sha"] != base,
                "An intermediate commit can advance master. Use the same-base recovery in docs/delivery.md.")
        linked |= any(parent["sha"] == base for parent in parents)
    require(linked and head in seen, "Missing reviewed endpoints in comparison")


def verify(number, head, base, review_id=None, *, record=None):
    check_ancestry(base, head)
    tree = api(f"git/trees/{head}")
    require(not tree["truncated"], "Incomplete root tree")
    required = {"repository-setup", "repository-setup-windows"}
    paths = {item["path"] for item in tree["tree"]}
    for path, job in (("Cargo.toml", "session-contract"), ("qa", "synthetic-profiles"),
                      ("android", "android-preview")):
        if path in paths:
            required.add(job)
    check_runs(api(f"commits/{head}/check-runs?per_page=100"), head, required)
    current_review_id = check_statuses(head, review_id)
    check_rules(api("rules/branches/master"))
    pr = pull(number)
    check_pr(pr, head, base, record)
    check_base(base)
    return pr, current_review_id


def confirm_merge(number, head, base, result):
    require(isinstance(result, dict) and result.get("merged") is True, "Merge unconfirmed")
    sha = result.get("sha")
    require(isinstance(sha, str) and OID.fullmatch(sha), "Merge commit SHA unconfirmed")
    commit = api(f"git/commits/{sha}")
    require(isinstance(commit, dict) and commit.get("sha") == sha, "Merge commit unconfirmed")
    parents = commit.get("parents")
    require(isinstance(parents, list) and all(isinstance(parent, dict) for parent in parents)
            and [parent.get("sha") for parent in parents] == [base, head],
            "Merge commit parents differ from the reviewed base and head. Inspect GitHub before retry.")
    merged = api(f"pulls/{number}")
    require(isinstance(merged, dict) and merged.get("merged") is True
            and merged.get("merge_commit_sha") == sha and isinstance(merged.get("head"), dict)
            and merged["head"].get("sha") == head, "Check merge result before board updates")
    return sha


def deliver(number, head, base, record=None, land=False):
    require(number > 0 and OID.fullmatch(head) and OID.fullmatch(base), "Use full head and master SHAs")
    require(not land or record is not None, "Cannot merge without independent review")
    digest = check_record(record, number, head, base) if record is not None else None
    pr, _ = verify(number, head, base, record=record)
    if not land:
        print("Read-only checks passed.", "Review record validated." if digest else "Review record still required.")
        return
    require(api("user")["login"] == OWNER, "Wrong coordinator account")
    if pr["isDraft"]:
        mutation = """mutation($id:ID!) {
          markPullRequestReadyForReview(input:{pullRequestId:$id}) {pullRequest {isDraft headRefOid}}
        }"""
        ready = api("graphql", "POST", query=mutation, variables={"id": pr["id"]})
        changed = ready["data"]["markPullRequestReadyForReview"]["pullRequest"]
        require(changed["isDraft"] is False and changed["headRefOid"] == head, "PR changed on promotion")
    pr, previous_review_id = verify(number, head, base, record=record)
    require(pr["isDraft"] is False, "PR returned to draft")
    # GitHub attaches a status to the head alone. Withdraw it on any
    # inconclusive result, including a lost response to the status POST.
    status_path = f"statuses/{head}"
    url = f"https://github.com/{REPO}/pull/{number}"
    count = len(record["reviews"])
    label = "review" if count == 1 else "reviews"
    try:
        attestation = api(status_path, "POST", state="success", context=CONTEXT,
                          description=f"PR #{number} | {count} independent {label} passed | base {base[:10]} | record {digest[:16]}",
                          target_url=url)
        review_id = confirm_review_status(attestation, "success")
        require(review_id != previous_review_id, "New review attestation reused the previous status ID")
        # GitHub can briefly report BLOCKED while the required status propagates.
        for attempt in range(3):
            if attempt:
                time.sleep(1)
            current = pull(number)
            check_pr(current, head, base, record)
            require(current["isDraft"] is False, "PR returned to draft")
            merge_state = current.get("mergeStateStatus")
            if merge_state != "BLOCKED":
                break
        require(merge_state == "CLEAN", "GitHub did not report a clean merge state")
        # GitHub enforces strict up-to-date protection, but PUT pins only the
        # head. Master can still move after the final read. Confirm both actual
        # merge parents before reporting success. Withdrawal cannot undo a merge.
        current, _ = verify(number, head, base, review_id=review_id, record=record)
        require(current["isDraft"] is False, "PR returned to draft")
        require(current.get("mergeStateStatus") == "CLEAN", "GitHub did not report a clean merge state")
        result = api(f"pulls/{number}/merge", "PUT", sha=head, merge_method="merge")
        merge_sha = confirm_merge(number, head, base, result)
    except (Exception, KeyboardInterrupt):
        try:
            withdrawal = api(status_path, "POST", state="failure", context=CONTEXT,
                             description=f"PR #{number} | merge unconfirmed, inspect GitHub before retry", target_url=url)
            confirm_review_status(withdrawal, "failure")
        except Exception as exc:
            raise Hold("Could not confirm review withdrawal. Inspect the PR and status before retry.") from exc
        raise
    print(f"Merged #{number} at {merge_sha}. Verify master CI and issue acceptance before marking Done.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pr", type=int)
    parser.add_argument("--head", required=True)
    parser.add_argument("--base", required=True)
    parser.add_argument("--record", type=Path, help="Local coordinator evidence, outside tracked files")
    parser.add_argument("--land", action="store_true", help="Promote, attest and merge the verified PR now")
    args = parser.parse_args()
    try:
        record = json.loads(args.record.read_text(encoding="utf-8-sig")) if args.record else None
        deliver(args.pr, args.head, args.base, record, args.land)
    except (Hold, OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.TimeoutExpired) as exc:
        message = str(exc) if isinstance(exc, Hold) else f"Invalid or unavailable evidence ({type(exc).__name__})"
        sys.exit(f"HOLD: {message}")


if __name__ == "__main__":
    main()
