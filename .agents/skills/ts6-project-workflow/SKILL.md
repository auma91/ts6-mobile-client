---
name: ts6-project-workflow
description: Plan and track TS6 Mobile Client epics, stories, tasks, bugs, and spikes. Use for backlog changes, issue triage, dependency mapping, choosing parallel work, or updating a task through review and completion.
---

# TS6 project workflow

Read [BACKLOG.md](../../../BACKLOG.md) for the GitHub Project and issue tracker links. If GitHub is unavailable, report which updates are pending.

- Plan each epic around a verifiable milestone. Split it into issues that state the outcome, acceptance criteria, parent issue, and blockers. For a spike, specify what evidence or decision it should produce. Check for existing issues before creating new ones.
- Use GitHub parent and sub-issue links and **Blocked by** relationships. Start with **Todo** and move to **In Progress** when work starts. If work is blocked, record the obstacle and the next action that can remove it.
- Before dispatch, name one observable result and the quickest safe check for it. Separate local restrictions from external requirements. Exercise the first uncertain step early and report what actually happened.
- Before opening a PR, inspect `git diff --stat origin/master...HEAD` against current master. Apply [size and sequence](../../../docs/delivery.md#size-and-sequence) before requesting the single review.
- For parallel implementation, pick independent, unblocked issues with clear outcomes. Give each writing worker a separate worktree and a clear file boundary. Keep interface changes and integration with the coordinating agent. Use pstack's `architect` for cross-boundary design and `swarm` for independent work when parallel execution is requested and available.
- Link the PR or verification result and record the checks that ran. Move to **Done** once the acceptance criteria are verified and any required PR is merged. Use `Closes #N` for a PR that completes the linked issue.

Follow [verified delivery](../../../docs/delivery.md) for adaptive capacity, independent review, automatic routine integration and board reconciliation. Checking or planning work can stay local. Make live issue and board changes within the scope the user requested.
