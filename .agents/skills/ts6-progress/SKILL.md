---
name: ts6-progress
description: Give the owner a compact, evidence-based TeamSpeak Mobile Client product update or recurring Session 3 digest. Use for product progress and roadmap check-ins. Keep engineering diagnostics for explicit technical requests.
---

Keep the overview short enough to scan on a phone. Start with local time and **Current focus**. Name the main product outcome, what changed since the previous digest and what the owner can try. If a decision is needed, lead with it. Put the deeper breakdown after the overview.

## Check before writing

1. Compare the previous digest with both coordinators' public updates, worktrees and latest milestone evidence. Read only. A desktop status alone cannot tell whether a CLI session stopped. Ignore older checkpoints superseded by new evidence.
2. Use [the project](https://github.com/users/auma91/projects/4) and linked issues, PRs and release evidence when accessible. Report the last verified state if one source is inaccessible. Never open secrets, run tests, change the board or steer the implementation session for a status check.
3. Follow [the product scope](../../../docs/product.md) and [release criteria](../../../docs/verification.md) in the project. Treat an issue marked Done as evidence of its defined scope only. Local logic, a screen mockup, a green check or a merged change cannot establish real-world usability. Screen viewing and broadcasting need separate evidence. Keep TS3 compatibility distinct from TS6-only capabilities.
4. Match active issues to recent coordinator updates, work in the corresponding checkouts and review results. Count each independent product outcome once. Two checkouts for the same Android preview are one workstream. A branch, an assignment or an unblocked issue alone does not prove work started.

## Snapshot

Use a two-column Markdown table headed **Product area** and **Status**. Keep the rows in this order. One colored circle plus a very short text label or concrete feature in every status cell. Never use color alone.

| Product area | What to assess |
| --- | --- |
| Rust core | Reconnect, safe room changes, message recovery |
| Servers & identity | TS3 and TS6 login, bookmarks, permissions |
| Android experience | Inbox, channel tree, minimized call, gestures |
| Voice | Two-way speech, mute, background, Bluetooth |
| Chat & files | Private and channel chat, uploads, downloads |
| Screen sharing | Watch, broadcast, stop and optional audio |
| Profiles & tools | Themes, emoji, multi-server, moderation |
| Polish & handoff | Accessibility, device readiness, signed build, Mac |

Use ⚪ Planned for future work, 🟡 Building or Checking for active work or partial results, 🟢 Verified only for the named product outcome proven in its intended setting, 🔴 Blocked for a real impediment stopping that area, and ⚪ Unverified if evidence is missing. A queued dependency is planned. If part works and another part is pending, name both briefly. Avoid percentages and estimated completion dates.

## Parallel work

After the product snapshot, show the owner how work moves between teams. Use one row per team and split a row only for genuinely independent work. Keep it short enough for a phone.

| Team | Verified change | Next or waiting on |
| --- | --- | --- |
| Rust | Latest engine behavior or fix | Next observable result or interface Android needs |
| Android | Latest Kotlin, screen or device result | Next real client flow or missing dependency |
| Shared review | Accepted, returned or merged work | Exact remaining fix or check |

Name the issue or feature and what changed this interval. Distinguish local work, independent review, merged code and live proof. A screen backed by samples is a preview. Keep Apple checks pending until Mac. State when a team is waiting and what another team can do independently.

For scheduled reports include a compact activity line. Verify each coordinator's state independently. Show active writers per team and shared reviewers by model, then distinct workers used in the last 30 minutes, merges to master and completed Windows sub-issues. Count a coding coordinator once. Exclude the reporting chat, completed workers, unused reservations and duplicate recovery PRs from live counts. Report unknowns honestly. Keep unchanged intervals to one paragraph covering both teams and their next action.

Close with **Next** for the next user-visible milestone or handoff that depends on these efforts. Include an owner request only if actionable. Link one useful source when it helps. Omit routine logs and test totals. Keep staffing details in the activity line. Explain technical problems only through their impact on users or delivery. Never include private server details.

At the end of Windows work, give one final summary with what is usable, preview or signed candidate status, unresolved limits, and whether to switch to Mac. The Session 3 scheduler stops there. Do not label an incomplete preview a release candidate.
