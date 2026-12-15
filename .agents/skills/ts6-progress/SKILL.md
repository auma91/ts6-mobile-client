---
name: ts6-progress
description: Give the owner a compact, evidence-based TeamSpeak Mobile Client product update or recurring Session 3 digest. Use for product progress and roadmap check-ins. Keep engineering diagnostics for explicit technical requests.
---

Keep the overview short enough to scan on a phone. Start with local time and **Current focus**. Lead with the Rust engine. Say what changed since the previous digest for server login, channel state, chat or voice, and what the owner can actually try. Distinguish offline behavior from a live server and report Android polish separately. If a decision is needed, lead with it. Put the deeper breakdown after the overview.

## Check before writing

1. Compare the previous digest with the active implementation chat's latest public updates, the checkout, and the latest milestone evidence. Read only. A desktop status alone cannot tell whether a CLI session stopped. Ignore older checkpoints superseded by new evidence.
2. Use [the project](https://github.com/users/auma91/projects/4) and linked issues, commits on `codex/windows-integration`, active worktrees and release evidence when accessible. Report the last verified state if one source is inaccessible. Never open secrets, run tests, change the board or steer the implementation session for a status check.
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

Always add **Parallel work** after the snapshot. Use a second, compact table with the columns **Workstream**, **Now** and **Next or waiting on**. Give each independent effort underway, just completed or actively blocked one short row. Use plain feature names. Put a concrete result, open problem or action in the middle and the next observable milestone or prerequisite on the right. Show what can continue alongside a blocked item. Group related tasks if more than six rows would be needed.

The detail must add information. For example, a Voice overview may say “🟡 Mic safety”. Its workstream row could say “Channel changes | Reproduced a delayed unmute | Check the mic stays off after moving”. Only report what the evidence supports. Separate design, sample-data previews, live-server behavior and actual device use. If only one effort is active, show it without implying others are running. If none can be verified, replace the second table with a short explanation. If nothing changed, say so once and keep the current snapshot.

Close with **Next** for the next user-visible milestone or handoff that depends on these efforts. Include an owner request only if actionable. Link one useful source when it helps. Omit routine build logs, tools, workers, PR numbers and test totals. Explain technical problems only through their impact on users or delivery. Never include private server details.

At the end of Windows work, give one final summary with what is usable, preview or signed candidate status, unresolved limits, and whether to switch to Mac. The Session 3 scheduler stops there. Do not label an incomplete preview a release candidate.
