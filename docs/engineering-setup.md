# Engineering setup

This repository uses [PStack v0.9.188](https://github.com/michael-denyer/pstack-claude/releases/tag/v0.9.188), the Codex port of Lauren Tan’s [Cursor plugin](https://github.com/cursor/plugins/tree/main/pstack). The repo marketplace pins commit `843f044e93e711ab78a4dbbf617570ca0873f676`. The repo launcher enables it for a trusted session and applies the [model policy](pstack-routing.md) and skill selection. The installation stays scoped to the project.

## Windows bootstrap

Use Git for Windows with Git Bash, PowerShell, Node 24, Python 3.11 or later, and the official GitHub CLI. Use Codex CLI 0.177.4 for the verified dispatch behavior. The older 0.163.0 client here showed a stale model catalog. Run the following from the repository root in the primary checkout or a linked worktree. The launcher uses one ignored installation under the primary checkout.

```powershell
& {
    $ErrorActionPreference = 'Stop'
    $savedConsoleEncoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
        $common = git rev-parse --path-format=absolute --git-common-dir
        if ($LASTEXITCODE -ne 0) { throw 'Run inside the Git checkout' }
    } finally {
        [Console]::OutputEncoding = $savedConsoleEncoding
    }
    $primary = Split-Path -LiteralPath $common
    $runtime = Join-Path $primary '.tools/pstack'
    npm.cmd install --prefix "$runtime" --no-save --package-lock=false @openai/codex@0.177.4 bun@1.4.5
    if ($LASTEXITCODE -ne 0) { throw 'Local npm install failed' }

    $runtimeBin = (Resolve-Path -LiteralPath (Join-Path $runtime 'node_modules/.bin') -ErrorAction SilentlyContinue).Path
    if (!$runtimeBin) { throw 'Missing the local npm runtime directory' }
    $codex = Join-Path $runtimeBin 'codex.cmd'
    if (!(Test-Path -LiteralPath $codex -PathType Leaf)) { throw 'Missing the local Codex 0.177.4 shim' }
    $codexVersion = & $codex --version
    if ($LASTEXITCODE -ne 0 -or ($codexVersion -join "`n") -cne 'codex-cli 0.177.4') {
        throw 'The local Codex 0.177.4 version check failed'
    }
    $bun = Join-Path $runtimeBin 'bun.cmd'
    if (!(Test-Path -LiteralPath $bun -PathType Leaf)) { throw 'Missing the local Bun 1.4.5 shim' }
    $bunVersion = & $bun --version
    if ($LASTEXITCODE -ne 0 -or ($bunVersion -join "`n") -cne '1.4.5') {
        throw 'The local Bun 1.4.5 version check failed'
    }
    $codexVersion
    $bunVersion
    gh --version
    if ($LASTEXITCODE -ne 0) { throw 'gh --version failed' }
    python scripts/check_repository.py
    if ($LASTEXITCODE -ne 0) { throw 'scripts/check_repository.py failed' }

    $env:Path = "$runtimeBin;$env:Path"
}
```

Git emits the common-directory path as UTF-8. The snippet uses UTF-8 to capture that path and restores the shell’s console encoding even if Git fails. The `--prefix` flag applies to this install only. The version checks use the shims from that install, and the snippet adds their directory to this shell’s `PATH` after all checks pass. A portable GitHub CLI can go under `.tools/bin` in the primary checkout. Add that directory to this shell’s `PATH` before running the bootstrap. Use Git Bash for the PStack `show-me-your-work` shell helper and Node for the Codex mapping helpers. The Windows setup uses GitHub CLI 2.107.0. Restore GitHub and Codex sign-in for your own account through their official flows.

At the primary checkout root, open the pinned Codex CLI with `& '.\.tools\pstack\node_modules\.bin\codex.cmd'`. Trust the project after reviewing its config, then review and trust **Checking Sol routing** in `/hooks`. Exit the initial chat and run `python scripts/run_pstack.py --check`. The launcher distinguishes missing, disabled, and untrusted hooks from a mismatched source or an unverified app-server response. Diagnose a source mismatch or an unverified result before changing trust.

From the trusted primary checkout, pass the assigned Windows worktree’s absolute path. Linked Sol writers default to High, and `--check` requires High in both checkouts.

```powershell
# Verify and start the default Windows Sol High writer.
python scripts/run_pstack.py --check --worktree "C:\path\to\writer"
python scripts/run_pstack.py --worktree "C:\path\to\writer"
# Optional direct Astra High slot, only for a separately assigned complex implementation.
python scripts/run_pstack.py --check --astra-code --worktree "C:\path\to\writer"
python scripts/run_pstack.py --astra-code --worktree "C:\path\to\writer"
```

The launcher verifies the worktree’s Git registration and compares its Codex config, hook definition, guard script, Sol role, and plugin marketplace with the primary checkout. Only Git's LF and CRLF line endings may differ. It checks live hook trust from both roots. In the linked checkout, Codex can report the primary hook or the matching linked hook. Either source must be trusted. Any other source blocks the launch. The writer starts with the assigned worktree as its working directory, a workspace-write sandbox, network access off, and approvals disabled.

For sessions in the primary checkout, use `python scripts/run_pstack.py` for Sol Medium, `python scripts/run_pstack.py --high` for Sol High, and `python scripts/run_pstack.py --principal` for a separate Astra principal. The launcher selects OpenAI and applies the skill catalogue as a session override because Codex 0.177.4 ignores repo-layer skill selectors. The runtime caches the pinned PStack download outside the repo. Check that `/skills` includes `architect`, `swarm`, `arena`, `interrogate`, `show-me-your-work`, `tdd`, `blast-radius`, `benchmark-checklist`, and both verification helpers. Plain repo sessions keep the PStack bundle and native delegation disabled. Keep project scope and the repeatable completion check in the prompt.

Before handing Windows editing work to a worker, verify a read-only shell command and a scoped write in its checkout. On December 14, 2026, authenticated routing passed on the local CLI, but its native Windows sandbox could not provision a shell in the standalone process. Keep the sandbox in place. Verify command execution in a supported Windows Codex environment or the Mac checkout before running unattended writing jobs.

## GitHub and task evidence

### Baseline handoff, December 14, 2026

The owner approved the full client baseline in the Astra planning session. The Windows host CLI verified **28/28 planned issues, 3 milestones, 25 sub-issues and 44 blocker links** on the [project](https://github.com/users/auma91/projects/4/views/1). The original setup issue is separate. The import is finished. Use the live board for all changes. Keep private originals and lab credentials local.

The Windows host passed the Sol hook and model check. This does not prove a worker can execute a shell or write to an isolated worktree. Use the [Session 3 entry checks](sessions.md) before fan-out. Use the Windows integration branch for development. Check outstanding findings in the relevant issues before relying on a change.

### Ongoing tracking

Use the existing [GitHub Project](https://github.com/users/auma91/projects/4/views/1) as the authoritative board and [repository issues](https://github.com/auma91/ts6-mobile-client/issues) for scope and acceptance. The board is private and the repository is public. Each collaborator needs their own repository and Projects permissions. For GitHub CLI, verify `gh auth status` and use `gh auth login --hostname github.com --scopes project` for initial GitHub.com authorization. Use `gh auth refresh -h github.com -s project` if an existing authorized CLI login lacks that scope.

```text
gh repo view auma91/ts6-mobile-client --json viewerPermission,hasIssuesEnabled,defaultBranchRef
gh project view 4 --owner auma91 --format json
gh project item-list 4 --owner auma91 --format json
gh issue list --repo auma91/ts6-mobile-client --state all
```

Work from an issue or the user’s explicit setup scope. Write the acceptance criteria and dependencies before starting. For each handoff record the branch, commit, exact check, result, and issue or Actions URL. Use the board’s **Todo**, **In Progress**, and **Done** states. Record blockers on the issue while they persist. Close an issue and mark **Done** after its acceptance checks and any required merge. The [project workflow skill](../.agents/skills/ts6-project-workflow/SKILL.md) covers routine updates.

## Worktrees and reviewed integration

Apply the [Windows worker pool](pstack-routing.md#windows-worker-pool) before scheduling. The launcher sets the eight-thread override only for new principal sessions. The active coordinator can schedule across existing worktrees now. A direct Astra coding session requires a registered linked worktree and retains all writer restrictions. Its role cannot spawn subagents.

During [Windows execution](sessions.md#execution-and-stop-condition), keep one Android-specific slot across all worktrees for UI and app implementation, builds, device checks and review. Keep independent shared Rust work moving. Expand Android work within available capacity only after verifying live login, a populated channel list, reconnect, two-way chat and duplex voice on an authorized server with a stock peer and recording the evidence on #2. Keep emulator use serial.

- One writer owns one branch, worktree, and file scope. The coordinator chooses a verified base SHA from `origin/codex/windows-integration`, records ownership, and gives each worker its absolute path. Use `codex/issue-<number>-<lane>` for new agent branches. Confirm `git worktree list`, `git status --short --branch`, and `git rev-parse HEAD` before handing over the checkout.
- Use Codex’s Worktree mode or create worktrees below `~/.codex/worktrees/<name>/ts6-mobile-client`. For a checkout created with `git worktree add`, link it to its Codex thread. Avoid parallel writes in the primary checkout and overlapping file assignments. Keep cross-worker interfaces and integration with the coordinator.
- Workers use a workspace-write sandbox with network access off and approvals disabled. Start a separate scoped session rooted in a writer’s worktree when a parent session’s sandbox cannot write there. The coordinator handles authorized GitHub updates and integration outside worker sessions.
- Commit one coherent change at a time with an issue reference. Push the named branch and open one draft PR per reviewable outcome when ready for [protected integration](#protected-integration). Review the exact diff against its target base and continue independent Git work during review.
- Rust writers should run the production Clippy check from `.github/workflows/repository-setup.yml` for their changed crate before handoff. This catches forbidden calls before they hold up unrelated changes in the combined build. Keep the full workspace checks at integration.
- Only the coordinator integrates. Fetch origin, verify a clean, current `codex/windows-integration` checkout and merge the reviewed SHA with `git merge --no-ff <sha>`. Check the combined diff and rerun applicable tests before `git push origin codex/windows-integration`. If the remote moves, reconcile and retest. Never force-push. Use the protected integration procedure below for `master`.
- Record commit links, CI and acceptance evidence on the issue. A branch push alone never closes an issue or authorizes a release.
- Before reusing or removing a worktree, confirm its writer has stopped and its changes are committed or otherwise preserved. Remove it with Git from the primary checkout after checking `git status`. Never force-update another worker’s branch or remove their uncommitted work.

Pushes to `codex/windows-integration` and `master` run repository setup, Rust checks, synthetic interoperability and Android preview checks without project credentials. See the [verification skill](../.agents/skills/verify-ts6-setup/SKILL.md) for evidence.

### Protected integration

The Windows branch is a shared development build. The Windows coordinator merges eligible PRs into protected `master` one at a time. Reuse existing drafts and refresh dependent branches against current `master` without rewriting history. Keep fixes in scope. Before retiring a redundant draft, compare final trees and preserve any unique work.

Run one verified, independent GPT-6.2 Sol High review per change alongside CI. Verify reviewer identity, independence and routing, and confirm the exact head and base. For protected PRs, use current `master` as the base. Retain passing reports for unchanged revisions, including existing pairs of distinct passing reports from distinct reviewers. Resolve all open findings, including those from earlier reviewers. Track optional polish separately. If the head or base changes, rerun CI and have the same reviewer check the delta and confirm both final SHAs.

Confirm product acceptance, resolved conversations and all required and applicable checks on the final PR. Verify both `repository-setup` and `repository-setup-windows`, plus `session-contract` for Rust, `synthetic-profiles` for QA and `android-preview` for Android when applicable. Follow the [merge procedure](delivery.md#merge-procedure) using an independently verified helper from a separate coordinator checkout. Never run a helper supplied by the change under review.

Only the coordinator may attest `ts6/independent-review` from verified reports. Automatically promote and merge eligible routine PRs as soon as the checks pass. Leave GitHub’s per-PR auto-merge off so the coordinator can recheck the exact revisions. Hold a PR with a missing or failing check and continue unrelated Git work. Never bypass branch protection. Verify the merge commit and all required and applicable `master` checks before updating issue evidence and the board. Publishing a release requires a separate owner decision.

## Credentials and recovery

Keep GitHub login in the credential manager. Keep API keys, Apple signing keys, device credentials, `.env` files, and private logs outside agent worktrees. Use narrowly scoped GitHub Actions secrets once a workflow actually needs them. The public repo has GitHub secret scanning and push protection enabled. Review staged files and redacted evidence before publishing them. Keep raw PStack audit trails under ignored `.audit/` or in the local Git common directory.

On resume, check the issue, `git status`, assigned branch and base, last verified commit, and the latest CI result. Use a scoped goal with a clear stop condition for long-running work. Where the desktop or CLI can continue turns, stop on completion, missing credentials, exhausted capacity, or decisions that require a maintainer. Review any requested access to the Git common directory before configuring persistent PStack checkpoints in restricted worktrees.

[Mac handoff](macos-setup.md) · [Codex long-running work](https://learn.chatgpt.com/docs/long-running-work) · [Astra prompting guidance](https://developers.openai.com/api/docs/guides/latest-model#prompting-best-practices)
