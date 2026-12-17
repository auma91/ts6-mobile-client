# Verified delivery for Windows and Mac

The owner authorized automatic integration of routine, reviewed project work. This is separate from publishing an app. Keep the current goal alive across review and CI waits. PStack supplies bounded implementation and review passes. On Windows, the Android coordinator schedules native app work within the [shared pool](pstack-routing.md#windows-worker-pool). Session 3 acts as integration coordinator for both teams and owns capacity, review scheduling and all merges. The merge procedure below is reserved for the integration coordinator.

## Scheduling loop

1. Refresh the [board](https://github.com/users/auma91/projects/4), open PRs, active writers and reviews. Follow real blocker links. Claim distinct files in separate worktrees. Record the acceptance criteria, branch and owner on the issue. Keep the oldest release-blocking work moving.
2. Recalculate capacity when a worker finishes, CI changes, an issue opens up or a probe fails. Count active workers across all sessions, including nested ones. On Windows use the [adaptive pool](pstack-routing.md#windows-worker-pool) to account for CPU, memory, build slots and direct Astra coding. Run Rust and Android concurrently within that pool. On Mac run `python scripts/delivery_capacity.py --writers 2 --reviewers 0 --ready 4 --reviews-due 2 --clean-batches 0 --failures 0 --verified` with **observed** counts. Reviews due counts individual seats. The output is a maximum. Fill free seats immediately without waiting for an entire wave. Retain six writer slots at most. Prioritize the independent reviewers of a waiting PR.
3. Start with four total slots. After two complete batches without capacity or routing failures allow six, after four allow eight. Use the lower of that limit and host capacity. Existing sessions can retain a lower ceiling. Never restart one to change it. Reset the clean count on overload, keep existing work and CI running, stop new dispatch and use the returned delay for one fresh restricted read probe. Double delays from 30 seconds up to 10 minutes. Require a successful scoped write test before writing. A trust, model or sandbox mismatch needs a real fix before probing again. No substitute models, skipped review seats or parallel retry storms.
4. PRs start as drafts. Keep building independent product work while a review or prerequisite waits. Use the agreed interface to prepare independent Android work while Rust changes are under review. Protocol qualification and controlled test preparation can start early. Never infer live compatibility. Keep shared changes under a single owner. Push reviewed branches and add sanitized evidence.
5. Assign **one independent [Sol High reviewer](pstack-routing.md)** per change. Count one review slot per ready change. Start review alongside CI on the exact final head and master base. Verify routing, isolation, identity and revision. The reviewer must be independent of every implementer. Focus on correctness, safety, regressions and acceptance criteria. Record optional polish separately. Resolve all blocking findings, including any already reported by another reviewer. After a fix, have the same reviewer check the delta and confirm the final revisions. Reuse a passing report on unchanged revisions. A missing or timed-out review cannot pass.
6. Follow the merge procedure below immediately when eligible. Verify master CI, update the PR evidence and close completed issues on the board. Leave partial work open. Refresh dependencies and claim the next ready work. When independent tasks remain, a single blocker never ends the Windows milestone.

## Size and sequence

- Give one owner the runnable Rust session. Prepare voice and chat in parallel. Try the first uncertain step on the real path as soon as it is safe. Distinguish local refusal, no reply and a remote error.
- Reuse existing controls and consent within scope. Reviewers should challenge each new prerequisite or abstraction. Identify the requirement, observed failure or risk it addresses and how to verify it. Remove redundant steps. Preserve destination checks, peer verification, credential protection and cancellation.
- Keep one observable behavior and its focused regression together. Split unrelated outcomes before review. Above **500 added lines or 12 changed files** across the whole PR, split it or have the same independent reviewer explain why a split would be unsafe or leave a broken intermediate state. Never trim tests to meet the target.
- Run focused checks while editing. Run full applicable checks on the combined candidate and required PR and master checks. Reuse evidence only where the verified delivery rules allow. Do not serialize unrelated work behind an Android preview build.
- Record the last working step, next blocker, owner of any missing external input and one reproducible next test on the existing issue. Keep live evidence distinct from offline results.

## Scope

The coordinator determines scope from the owner's instructions and the actual diff. Escalate material product or visual decisions, feature loss, consequential architecture, licensing, privacy or security changes, new costs or service dependencies, credentials or signing access, destructive operations and changes to the approval boundary. Wait for explicit owner authorization for the affected decision. Never publish, tag a release, upload binaries or change external services under a routine merge. This policy allows GitHub project tracking, CI and ordinary project PR integration.

## Required evidence

Use a trusted copy of `scripts/verified_delivery.py` from a separate coordinator checkout, never code from the PR being evaluated. Before the first integration use the inspected delivery branch. Set the GitHub CLI on PATH. The coordinator, not a worker, checks actual results against the issue and the [release criteria](verification.md), including native builds, screenshots, accessibility, hardware, interoperability and privacy checks wherever the change requires them. Link a redacted summary on the PR. Never claim that a partial change passed a device or release gate.

Prepare a local JSON object under the primary checkout's ignored `.audit` directory. Use real, verified evidence only. Never copy this private file into a PR, branch or worker prompt.

| Key | Value |
| --- | --- |
| `repo`, `pr`, `head`, `base` | `auma91/ts6-mobile-client`, numeric PR, full head and master commit IDs |
| `scope` | `routine` or `owner-approved`. For the latter add `owner_decision` with the exact authorized scope |
| `implementation` | List of implementer identities including the coordinator if it contributed |
| `acceptance`, `verification`, `privacy` | Concrete results against acceptance criteria, applicable checks and data-handling review |
| `approved`, `blockers` | Coordinator verdict as a boolean, plus a list of remaining findings or decisions. Only true and an empty list pass |
| `reviews` | One independent report with `worker` (unique session identity), `head`, `base`, `model` (`gpt-6.2-sol`), `effort` (`high`), `guard_verified` (true), `result` (`PASS`), `findings` (empty list) and `report` (specific evidence). Existing pairs are accepted if both reviewers and reports are distinct and both pass. |
| `reviews[].keep_together` | Only above the [size thresholds](#size-and-sequence), include the reviewer's reason in that same report. The trusted helper checks GitHub totals at each verification through merge. Size requires no extra reviewer or owner sign-off. |

The coordinator verifies provenance against the actual worker events. The helper validates every supplied report and posts the review count and digest from the owner account. Keep reports private. Do not let PR authors supply their own attestation. Never run this helper with credentials from an untrusted branch or a PR-triggered workflow.

## Merge procedure

Run `python scripts/verified_delivery.py NUMBER --head FULL_HEAD_SHA --base FULL_MASTER_SHA --record PATH`. This inspects the current PR and evidence without writing. Omit the record only for preliminary diagnosis. From the same trusted checkout add `--land` to perform the reviewed merge. No routine owner prompt is needed.

- Require a project-owned `codex/` branch into `master`, clean merge, current base, resolved conversations, no outstanding review requests, all checks successful and the expected Actions jobs. Require `session-contract` for Rust, `synthetic-profiles` for QA and `android-preview` for Android. A missing job blocks delivery. The setup job also exercises the delivery tests after this workflow lands.
- GitHub enforces the [master rules](../.github/verified-delivery.json), including an up-to-date branch, PR, resolved conversations, `repository-setup` from GitHub Actions and `ts6/independent-review`. Use the immediate head-pinned merge when green. Do not arm an unattended merge before a verdict. The GitHub auto-merge option alone cannot verify independent reports.
- The [GitHub merge endpoint](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request) pins the head only. Require protected PR updates and strict checks. Before promotion and again before merging, compare the complete set of commits ahead of master. Hold incomplete comparisons and intermediate commits with the reviewed base as first parent. Such a commit could be the start of a competing protected update already reachable from the head. Strict checks exclude a newer base outside the head's ancestry. Use [same-base recovery](#same-base-recovery) if this blocks a ready branch.
- Require agreement between the combined status and the latest history entry for every external context. This catches changes between reads. Keep the final master check and actual merge-parent verification. These checks assume normal protected GitHub merges, with no bypass or edits to protection.
- Any head or base change invalidates the record. Integrate current master in the PR branch without force-pushing. Rerun checks and review. If GitHub is still calculating, wait and verify again. The helper checks the current master SHA again immediately before merging. If the merge cannot be confirmed it attempts to replace its success status with a failure. After interruption, timeout or failure, inspect the PR, merge commit, master and status before retrying. Never assume rollback succeeded. Never bypass protection or synthesize success. Hold a newly discovered blocker and invalidate the coordinator status on that head if previously set.
- Keep parallel PRs open but merge serially. Land the approved baseline first. Refresh each dependent branch against actual master, then repeat. Retain the current review and board trail, and keep release decisions with the owner.

## Same-base recovery

An intermediate commit can trigger the ancestry hold even on a routine follow-up fix. Preserve the original branch, PR, reviews and CI. No other change needs to land first.

1. Fetch and confirm the current master and original PR head. Resolve any outstanding findings on the source branch. Verify master is its ancestor. If the source changes, start this comparison again. Identify the original issue, PR and full source SHA in the recovery record.
2. Create a fresh linked worktree and unused `codex/` branch at that exact master commit. In the clean worktree run `git merge --squash <source-sha>`. Check `git diff --cached --check` and require `git write-tree` to equal `git rev-parse "<source-sha>^{tree}"`. Stop on any mismatch or conflict.
3. Make one Conventional Commit naming the issue. Credit the source authors and link the source PR and full SHA in its body. Verify the only parent is the checked master and the tree still equals the source. Push the new branch normally. Open a replacement draft and cross-link the two PRs, including the findings and resolutions. Leave the original on hold.
4. Require fresh CI and one independent Sol High review on the new PR, head and base. Use the same reviewer for the recheck. Never copy a status or reuse the old record. If more fixes are needed, preserve them and repeat from their exact SHA on another fresh branch. Run the normal helper and verify the resulting merge and master CI before closing the original draft as superseded.
