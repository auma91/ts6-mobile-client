# PStack model routing

Apply this repo’s routing to every PStack delegation, including nested spawns, challengers, and reviewers. The trusted project’s [Codex config](../.codex/config.toml) and [agent role](../.codex/agents/ts6-sol.toml) pin GPT-6.2 Sol. Codex 0.177.4 listed it with medium and high reasoning. GPT-6.3 Sol was absent from the signed-in model catalog. Use GPT-6.3 Astra in a separate, explicitly selected principal session for major architecture or planning decisions.

Use the OpenAI provider and an explicit `spawn_agent` call with `agent_type: "ts6-sol"`, `model: "gpt-6.2-sol"`, `reasoning_effort: "medium"` or `"high"`, and `fork_turns: "none"`. Always supply the fork mode explicitly. Give the worker a scoped brief. This applies even when the parent is Astra, and each child that delegates repeats these fields. Start at four concurrent workers across sessions and increase to six then eight only under [verified delivery](delivery.md). Count reviewers in the same pool. Maximum delegation depth is two.

Run from the trusted primary checkout root with `scripts/run_pstack.py`. Check `/hooks` for **Checking Sol routing** and trust this repo’s hook after reviewing it. The launcher checks trust before enabling the filtered PStack catalogue and native subagents, and selects the OpenAI provider for the session. Codex custom agents inherit the parent’s provider. Start fan-out only when the host exposes explicit model and effort fields and the pinned Sol model is available. On a failed check, rejected model, or capacity error, stop dispatching and report the blocker.

## Upstream role overrides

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

Default reasoning effort is medium. Apply the same rule to unlisted dispatches, including architect helpers, verification, and the review that follows `show-me-your-work`. The same-family review can validate the trail. When PStack requires cross-family review, record that gate as pending and route it to the principal for a separate decision. Keep mandatory independence checks open when their requirements remain unmet.

The upstream port permits `auto`, inheritance, role defaults, nearest-model retries, and sequential degradation for some skills. The guard rejects model substitution and missing model, role or effort. Verify the fork mode in the native request as well. Omission can inherit context. A sequential check can be recorded as such when useful, with no claim that it satisfied independent review. A rejected model or missing worker remains a blocker.

Use the prioritized skills explicitly. Leave the upstream **Loading pstack routing** hook untrusted or off so its project-wide routing prompt stays inactive. The repo’s own dispatch hook is separate. Tool hooks are a guard on the supported native dispatch path. Use the documented CLI and check hook state on a fresh clone before relying on it.

## Verification record

On December 14, 2026, the signed-in Windows CLI 0.177.4 exposed 13 selected PStack entry points through the scoped session flags, and a plain session exposed zero. A one-off read-only test of the reviewed local hooks rejected a missing model and low reasoning effort. Runtime records showed GPT-6.2 Sol at medium and high for the direct workers, and GPT-6.2 Sol at medium for the depth-two worker using the OpenAI provider. The live check used the per-invocation hook test mode. A fresh session still requires local hook trust before dispatch.

For a future model change, check the signed-in catalog, update the repo config and worker role together, and repeat the negative and nested checks. If a model request reports substitution or a reserve model, stop and record it as a routing failure.

[Codex subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents) · [Codex hooks](https://learn.chatgpt.com/docs/hooks) · [Pinned PStack Codex mapping](https://github.com/michael-denyer/pstack-claude/blob/v0.9.188/plugins/pstack/skills/poteto-mode/references/codex-tools.md)
