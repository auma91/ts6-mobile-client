# PStack model routing

Apply this repo’s routing to every PStack delegation, including nested spawns, challengers, and reviewers. The trusted project’s [Codex config](../.codex/config.toml) and [agent role](../.codex/agents/ts6-sol.toml) pin GPT-6.2 Sol. Codex 0.177.4 listed it with medium and high reasoning. GPT-6.3 Sol was absent from the signed-in model catalog. Use GPT-6.3 Astra in a separate, explicitly selected principal session for major architecture or planning decisions.

Use the OpenAI provider and an explicit `spawn_agent` call with `agent_type: "ts6-sol"`, `model: "gpt-6.2-sol"`, `reasoning_effort: "medium"` or `"high"`, and `fork_turns: "none"`. Always supply the fork mode explicitly. Give the worker a scoped brief. This applies even when the parent is Astra, and each child that delegates repeats these fields. The checked-in default is four subagents per session with a maximum depth of two. A scoped principal launch allows eight. The coordinator counts workers across processes, including nested work.

Run from the trusted primary checkout root with `scripts/run_pstack.py`. Check `/hooks` for **Checking Sol routing** and trust this repo’s hook after reviewing it. The launcher checks trust before enabling the filtered PStack catalogue and native subagents, and selects the OpenAI provider for the session. Codex custom agents inherit the parent’s provider. Start fan-out only when the host exposes explicit model and effort fields and the pinned Sol model is available. Stop dispatch on a failed verification or model mismatch. On capacity errors use the pool recovery procedure.

## Windows worker pool

Session 3 owns the global count across both teams and all worktrees. Include pending launches, active writers, independent reviewers and nested workers. A coordinator that writes counts as a writer. Recount at dispatch and completion, reserve before launching, and release only after confirming completion. No duplicate work or overlapping file ownership. Continue the current Windows session without a restart. The running CLI keeps its original per-session limit. Use existing independent worktree sessions within the shared allowance.

Use the [capacity calculator](../scripts/worker_pool.py) on completion, blocker changes and before dispatch. Refill free slots immediately with independent work. Count only unassigned, unblocked tasks with distinct file ownership. Count one review per change, run it alongside CI and keep merging serially. Complex work is the eligible subset of ready coding. Count all running builds separately.

Two GPT-6.3 Astra High coordinators run Windows delivery. Session 3 owns Rust, the shared binding contract, global capacity, independent reviews and protected merges. The Android coordinator owns Kotlin integration, Compose and device verification. It dispatches verified Sol High writers within its reservation and hands off tested draft PRs to Session 3. Keep one owner per interface. Use PStack architect for unresolved boundaries and swarm for independent branches. Give each writer an issue, file scope, observable outcome and focused check.

Session 3 reserves capacity before Android dispatch. Count a reserved slot once, including when filled. Hold the slot for that team, but count a live worker only after launch. Keep due reviews moving. With four slots aim for two writers per team if no reviews are due. At eight aim for three per team and two flexible review or verification slots. Return unused capacity promptly. Both teams observe the lower host and ramp limits. Reserve at most two heavy builds across teams and hand over the single emulator explicitly.

Each coordinator updates only its own ignored note in the primary checkout, `.tools/windows-rust-lead.md` or `.tools/windows-android-lead.md`. Read the other note on assignment, build handover and completion. Record current reservations, owners, branches, next dependency and any ready draft with its head, base and checks. Confirm released slots before reuse. After an interruption reconcile actual workers, worktrees and PRs before reassigning anything. Keep durable outcomes on the relevant issue.

Prepare native UI and adapters in parallel with the transport. Test a muted connection, real channels and members, disconnect and fresh reconnect together first. Keep preview, local two-client, stock-peer and device evidence distinct. Apply issue dependencies to final integration and record [handoff readiness](verification.md#shared-engine-handoff-readiness) on #2 before switching machines.

Avoid a standing workflow coordinator. If repeated delays are measurable, use at most one otherwise free Sol slot for a bounded improvement. Measure the same workload before and after, preserve every check and return the slot to product work. Never delay a ready feature or review to tune scheduling.

```powershell
python scripts/worker_pool.py --writers 2 --reviewers 2 --ready 4 --reviews-due 0 --astra-writers 0 --complex-ready 1 --builds 1 --clean-batches 4 --failures 0 --verified --astra-verified
```

Only set verification flags after confirming routing and sandbox. This reports admission limits. Each coordinator dispatches within the shared allocation. Prioritize reviews, then fill only useful independent slots. Start at four, allow six after two clean batches and eight after four. Count prior confirmed batches in the same session. On overload reset the clean count and wait for the reported backoff. Recheck routing before resuming. A failed guard or sandbox check stops new work.

Windows samples CPU, available RAM and free checkout space. At 60%, 75% and 90% CPU, or under 12, 8 and 4 GiB available RAM, reduce the ceiling to six, four and zero new admissions respectively. The same limits apply below 40, 20 and 10 GiB free disk. Use the lowest limit. Without host readings cap at four. Limit heavy local builds to two across all workers and never terminate running work to shrink the pool.

### Direct coding sessions

Reserve at most two slots for distinct, exceptionally complex implementation tasks, such as Rust protocol lifetime or audio concurrency. Use GPT-6.3 Astra High directly in a restricted linked worktree with delegation disabled. Prefer one direct writer over adding a supervisor for it. Use GPT-6.2 Sol High for all other Windows implementation and for the single independent review of each change. Run the review alongside CI and keep the same reviewer for fixes. See [verified delivery](delivery.md). Native subagent routing stays Sol-only, including when the coordinator is Astra. Keep the Mac phase on its existing policy.

On Windows, the launcher defaults to Sol High for `--worktree`. Both checkouts must advertise High for the selected model, including when running `--check`. On Mac and Linux, linked Sol writers default to Medium and can select High with `--high`.

If Astra is unavailable, confirm that its writer has stopped or never started. Preserve its changes and reassign that slot explicitly to verified GPT-6.2 Sol High. Never substitute Astra for Sol or change an active writer in place. Do not use a fallback to work around a trust, sandbox, model mismatch or permission failure.

## Upstream role overrides

Both Windows teams use High for every implementation and independent review, including swarm assignments. This overrides the role defaults below for those tasks.

This table overrides every row of PStack’s `plugins/pstack/models.json` for this repository. The Codex port’s `setup-pstack` ordinarily writes user-level instructions, so the repo instructions and native agent configuration carry the policy here.

| PStack role | Model and effort |
| --- | --- |
| `feature, refactoring` | GPT-6.2 Sol at medium, or high for complex changes |
| `bug-fix` | GPT-6.2 Sol at medium for a narrow fix, high for diagnosis across boundaries |
| `perf-issue` | GPT-6.2 Sol at high |
| `hillclimb` | GPT-6.2 Sol at high |
| `judgment and prose` | GPT-6.2 Sol at medium, or high for complex engineering judgment |
| `strongest judgment` | GPT-6.2 Sol at high for delegated work. Major decisions go to the separately selected Astra principal |
| `arena runners` | Two independent GPT-6.2 Sol seats at high, brief each separately |
| `arena cross-judge pool` | Empty. Report the cross-family phase as skipped and retain the separate scoring pass |
| `swarm workers` | GPT-6.2 Sol at medium for routine work and high for complex work, including experiments and verification |
| `delivery review` | One independent GPT-6.2 Sol reviewer at high. Skip panel workflows for routine delivery. |
| `interrogate reviewers` | Use a separate panel only for an explicitly requested adversarial exercise. Keep reviewers on GPT-6.2 Sol at high. |
| `thermos reviewers` | GPT-6.2 Sol at high if the role is explicitly enabled. The skill is disabled in this repo |
| `no-comments reviewer` | GPT-6.2 Sol at medium if the role is explicitly enabled. The skill is disabled in this repo |

Within these role defaults, use Medium for unlisted dispatches, including architect helpers, verification, and the review that follows `show-me-your-work`. The same-family review can validate the trail. When PStack requires cross-family review, record that gate as pending and route it to the principal for a separate decision. Keep mandatory independence checks open when their requirements remain unmet.

The upstream port permits `auto`, inheritance, role defaults, nearest-model retries, and sequential degradation for some skills. The guard rejects model substitution and missing model, role or effort. Verify the fork mode in the native request as well. Omission can inherit context. A sequential check can be recorded as such when useful, with no claim that it satisfied independent review. A rejected model or missing worker remains a blocker.

Use the prioritized skills explicitly. Leave the upstream **Loading pstack routing** hook untrusted or off so its project-wide routing prompt stays inactive. The repo’s own dispatch hook is separate. Tool hooks are a guard on the supported native dispatch path. Use the documented CLI and check hook state on a fresh clone before relying on it.

## Verification record

On December 14, 2026, the signed-in Windows CLI 0.177.4 exposed 13 selected PStack entry points through the scoped session flags, and a plain session exposed zero. A one-off read-only test of the reviewed local hooks rejected a missing model and low reasoning effort. Runtime records showed GPT-6.2 Sol at medium and high for the direct workers, and GPT-6.2 Sol at medium for the depth-two worker using the OpenAI provider. The live check used the per-invocation hook test mode. A fresh session still requires local hook trust before dispatch.

For a future model change, check the signed-in catalog, update the repo config and worker role together, and repeat the negative and nested checks. If a model request reports substitution or a reserve model, stop and record it as a routing failure.

[Codex subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents) · [Codex hooks](https://learn.chatgpt.com/docs/hooks) · [Pinned PStack Codex mapping](https://github.com/michael-denyer/pstack-claude/blob/v0.9.188/plugins/pstack/skills/poteto-mode/references/codex-tools.md)
