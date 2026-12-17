# Engineering sessions

The product baseline and compact illustrated night direction are approved. Read [AGENTS.md](../AGENTS.md), [DESIGN.md](../DESIGN.md), the [product matrix](product.md), [architecture](architecture.md), [compatibility](compatibility.md), [threat model](threat-model.md) and [release checks](verification.md). The [original concepts](references/README.md) and design decisions travel with Git. No private screenshots or credentials are needed to start.

## Session 3 · Windows

Resume the existing Windows sessions when available. Session 3 leads Rust and is the sole integrator. A dedicated Android coordinator plans and delegates native app work. Both run GPT-6.3 Astra High and use the [same adaptive pool](pstack-routing.md#windows-worker-pool) across worktrees. Keep product decisions with the owner.

On a fresh setup use the trusted Desktop project or launch the principal from PowerShell with `python scripts/run_pstack.py --principal`. Verify the existing sessions and reservations before starting either role. The Android coordinator reads the same baseline, takes the first unclaimed Android issue within its allocation, and returns draft PRs and evidence to Session 3. Keep the Windows goal and review queue with Session 3.

Start the Windows goal in Session 3.

```text
/goal Execute Session 3 in docs/sessions.md. Complete all feasible Windows work on the portable Rust engine and polished Android release candidate. Verify routing and worktrees, then resume the open Windows priorities on #2 and #10. Follow the approved design, real server compatibility matrix and release gates. Use verified Sol subagents and at most two direct Astra High coding sessions. Continue independent work when blocked. Finish with verified evidence, synchronized GitHub tracking and a pushed docs/MAC_HANDOFF.md, then notify the owner to switch to Mac. Do not publish releases.
```

### Entry checks

1. Check `/status`, `/skills` and `/hooks`. Confirm the actual coordinator, selected PStack skills and **Checking Sol routing**. Use [model routing](pstack-routing.md) for every direct and nested spawn. Run a single read-only Sol probe that reports its checkout and HEAD. Verify the requested role, actual model, effort, provider and hook execution. Confirm a scoped write in a disposable path in a writer's own worktree before assigning work. If any check fails, stop dispatch and report the failing check. No fallback workers or claims of independent review.
2. Read the [board](https://github.com/users/auma91/projects/4/views/1), [Windows milestone](https://github.com/auma91/ts6-mobile-client/issues/2) and [first contract issue](https://github.com/auma91/ts6-mobile-client/issues/3). Check Git status, worktrees, remote branch ancestry, branch heads and CI. Verify the approved baseline is present. Preserve any local edits. Keep #3 open until all scenarios, mock ports and required reviews pass.
3. Run `python scripts/check_repository.py`. Use the latest verified `codex/windows-integration` commit for Rust checks. Match its HEAD to the intended revision and confirm `Cargo.toml`, `Cargo.lock` and the replay tests are present. Run Rust formatting, Clippy, locked offline tests and `python scripts/check_contract.py` there. Locate the installed Android SDK and emulator, then verify the actual JDK, Gradle, NDK, CMake, SDK tools, ARM64 and emulator Rust targets. Test emulator launch and ADB access. Install missing tooling only within authorized access. Retain separate physical device checks for audio, Bluetooth, screen capture, power and signing.
4. Prove the coordinator can perform Git, worktree, dependency and authenticated GitHub operations under the active permissions. A successful host PowerShell check does not guarantee the same access in agent shells. Keep sandbox and hook policy intact. Where a host action is required, give the owner one scoped request and continue independent work. Keep credentials out of worker prompts and logs.

### Execution and stop condition

Prioritize the shared Rust engine. Prove safe channel moves and cleanup after failed identity unlock. Resolve adapter provenance and compatibility blockers and test direct server entry, truthful client identity, server trust and cancellation. On authorized servers, prove login, channel listing, two-way chat with a stock peer, reconnect and duplex voice. Keep simulated and live results separate.

Use the live dependency graph and [worktree procedure](engineering-setup.md). Keep Git development and [protected PR integration](engineering-setup.md#protected-integration) moving independently. Run independent work on voice, storage, bindings and interoperability as prerequisites clear, using the current pool allowance. Run Rust and Android in parallel. Follow the [shared Windows pool](pstack-routing.md#windows-worker-pool) and [work sequencing](delivery.md#size-and-sequence). Run one independent Sol High review per change alongside CI and automatically merge eligible routine PRs through [verified delivery](delivery.md). Preserve a dedicated polish pass against [DESIGN.md](../DESIGN.md) before release. Continue until Windows gates pass or every remaining Windows action has a specific external blocker. Xcode alone never ends Windows work.

Test direct TS3 and TS6 connections, identity, permissions, messaging, files, duplex voice, reconnect, background audio, Bluetooth, secure storage, accessibility, display performance, screen viewing and broadcasting with stock peers. Cover feasible desktop and Discord-style features, CI, emulator and physical hardware, APK and AAB checks. Use authorized isolated targets only. Track regressions and retest fixes. No Apple frontend, integration, Xcode or remote Mac builds on Windows. Ask for product tradeoffs, consequential changes, missing access and irreversible actions only.

[The preview handoff](https://github.com/auma91/ts6-mobile-client/issues/21) records earlier checks. Switch machines only after meeting [shared engine handoff readiness](verification.md#shared-engine-handoff-readiness). Push reviewed work and preserve named outstanding branches. Refresh `docs/MAC_HANDOFF.md` at that time. Include the exact implementation SHA and remote branch, CI and commit links, tool and skill versions, setup and replay commands, fixture and artifact hashes, device evidence, Android status, open blockers and ordered Apple steps. Separate passed, failed, blocked and untested checks. Verify the handoff commit is on the remote and report its SHA to the owner. A preview must retain open RC gates. If publishing the handoff is blocked, preserve it locally and report the missing step.

## Session 4 · Mac

Start a separate session after the Windows handoff. Check out its named revision, follow [Mac setup](macos-setup.md), and launch `python3 scripts/run_pstack.py --high` for GPT-6.2 Sol High. Use a separate Astra principal for consequential decisions. Repeat the live checks on this host. Keep the pinned Sol version until a replacement passes the routing procedure.

```text
/goal Execute Session 4 in docs/sessions.md from docs/MAC_HANDOFF.md. Verify the handoff commit, tools, routing and shared tests. Complete native iPhone and iPad delivery to the approved design and release gates, maintain Android parity and synchronize GitHub evidence. Use Sol-only workers, PStack engineering and GStack device QA and design review. Continue independent work despite blockers. Report verified results or the exact remaining gates and minimum input. No publication without approval.
```

Begin with [Mac restore](https://github.com/auma91/ts6-mobile-client/issues/22). Reproduce the shared snapshots, build Rust for Apple targets, verify UniFFI/Swift cancellation and packaging, and validate secure storage, audio routing and lifecycle before full feature integration. Preserve approved research and design. Split SwiftUI/UIKit, shared engine, media, Android parity and QA work by actual dependencies. Test real connectivity, two-way voice and messaging, reconnect, interruptions, Bluetooth, permissions, secure storage, sharing, accessibility, responsive layouts, performance and signed Release builds.

Use compatible GStack `ios-qa`, `ios-design-review` and `ios-fix` on physical Debug devices. Keep the bridge local and Debug-only. Use XCUITest and manual device tests for unsupported cases. Run `ios-clean` and inspect the archived Release build for instrumentation. Request iPhone and iPad access when hardware validation starts. Keep missing evidence explicit. Fix routine findings, retest, and follow the same [verified delivery](delivery.md) rules for board updates, review and automatic routine merging.
