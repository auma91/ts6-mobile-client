---
name: verify-ts6-setup
description: Verify repository setup, Codex and PStack routing, GitHub access, or CI for the TS6 Mobile Client. Use before treating a setup or tooling change as complete.
---

# Verify TS6 setup

Run `python scripts/check_repository.py` on Windows or `python3 scripts/check_repository.py` on macOS. It checks the pinned agent and project config, exercises allowed and denied hook inputs, checks ignore rules, and verifies the board link.

For Codex changes, open the checkout with the CLI version in [engineering setup](../../../docs/engineering-setup.md). Confirm the prioritized skills and repository dispatch hook are discovered. If routing changed, follow [PStack model routing](../../../docs/pstack-routing.md) and use a bounded read-only live test. Record the observed model and effort, whether the hook ran, and any host limits. A policy fixture alone proves the hook’s response to that input.

For GitHub changes, verify the expected repository, issue, and project item using authenticated `gh` reads. Link the commit or exact GitHub Actions run in review evidence. Keep raw logs local and redact credentials, device identifiers, and private account data from shared evidence.

This repository check covers setup. Add an application verification skill with actual test entry points once application development is authorized and those entry points exist.
