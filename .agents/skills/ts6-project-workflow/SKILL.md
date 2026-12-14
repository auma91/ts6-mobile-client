---
name: ts6-project-workflow
description: Plan and track TS6 Mobile Client epics, stories, tasks, bugs, and spikes. Use for backlog changes, issue triage, dependency mapping, choosing parallel work, or updating a task through review and completion.
---

# TS6 project workflow

Read [BACKLOG.md](../../../BACKLOG.md) for the current milestone, status definitions, and GitHub setup. Use the linked GitHub Project and its issues when connected. Until the project is linked, update `BACKLOG.md`. If an established GitHub board is temporarily unavailable, report which updates are pending and keep the board as the tracker.

- Plan each epic around a verifiable milestone. Split it into issues that state the outcome, acceptance criteria, parent issue, and blockers. For a spike, specify what evidence or decision it should produce. Check for existing issues before creating new ones.
- Use GitHub parent and sub-issue links and **Blocked by** relationships when available. Move verified, unblocked work to **Ready**. Set **In Progress** when work starts. For **Blocked**, record the obstacle and the next action that can remove it.
- For parallel implementation, pick independent **Ready** issues and give each writing worker a separate worktree and a clear file boundary. Keep interface changes and integration with the coordinating agent. Use pstack's `architect` for cross-boundary design and `swarm` for independent work when parallel execution is requested and available.
- For **In Review**, link the PR or verification result and record the checks that ran. Move to **Done** once the acceptance criteria are verified and any required PR is merged. Use `Closes #N` for a PR that completes the linked issue.

Checking or planning work can stay local. Make live issue and board changes within the scope the user requested.
