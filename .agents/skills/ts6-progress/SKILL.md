---
name: ts6-progress
description: Give the owner a compact, evidence-based TeamSpeak Mobile Client product update or recurring Session 3 digest. Use for product progress and roadmap check-ins. Keep engineering diagnostics for explicit technical requests.
---

Put the answer on one phone screen when possible. Use local time and a one-sentence headline giving the most meaningful change and what the owner can try. If a decision is needed, lead with it.

## Check before writing

1. Compare the previous digest with the active implementation chat's latest public updates, the checkout, and the latest milestone evidence. Read only. A desktop status alone cannot tell whether a CLI session stopped. Ignore older checkpoints superseded by new evidence.
2. Use [the project](https://github.com/users/auma91/projects/4) and linked issues, PRs and release evidence when accessible. Report the last verified state if one source is inaccessible. Never open secrets, run tests, change the board or steer the implementation session for a status check.
3. Follow [the product scope](../../../docs/product.md) and [release criteria](../../../docs/verification.md) in the project. Treat an issue marked Done as evidence of its defined scope only. Local logic, a screen mockup, a green check or a merged change cannot establish real-world usability. Screen viewing and broadcasting need separate evidence. Keep TS3 compatibility distinct from TS6-only capabilities.

## Snapshot

Use one two-column Markdown table headed **Product area** and **Status**. Keep the rows in this order. One colored circle plus a very short text label or concrete feature in every status cell. Never use color alone.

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

## Detail

Under **What's changed**, give up to two short bullets with a specific user action and its outcome. Under **Next**, name the next one or two features in dependency order. Include an owner request only if actionable. If nothing changed, say so once and keep the table. Link one useful source when it helps. Omit routine build logs, tools, workers, PR numbers and test totals. Explain technical problems only through their impact on users or delivery. Never include private server details.

At the end of Windows work, give one final summary with what is usable, preview or signed candidate status, unresolved limits, and whether to switch to Mac. The Session 3 scheduler stops there. Do not label an incomplete preview a release candidate.
