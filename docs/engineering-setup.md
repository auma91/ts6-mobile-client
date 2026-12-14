# Engineering setup

This repository uses [PStack v0.9.188](https://github.com/michael-denyer/pstack-claude/releases/tag/v0.9.188), the Codex port of Lauren Tan’s [Cursor plugin](https://github.com/cursor/plugins/tree/main/pstack). The repo marketplace pins commit `843f044e93e711ab78a4dbbf617570ca0873f676`. The repo launcher enables it for a trusted session and applies the [model policy](pstack-routing.md) and skill selection. The installation stays scoped to the project.

## Windows bootstrap

Use Git for Windows with Git Bash, PowerShell, Node 24, Python 3.11 or later, and the official GitHub CLI. Use Codex CLI 0.177.4 for the verified dispatch behavior. The older 0.163.0 client here showed a stale model catalog. From the checkout root, install the pinned runtime tools into the ignored local directory.

```powershell
npm install --prefix .tools/pstack --no-save --package-lock=false @openai/codex@0.177.4 bun@1.4.5
$runtimeBin = (Resolve-Path .tools/pstack/node_modules/.bin).Path
$env:Path = "$runtimeBin;$env:Path"
codex --version
bun --version
gh --version
python scripts/check_repository.py
```

A portable GitHub CLI can go under `.tools/bin`. Add that directory to this shell’s `PATH`. Use Git Bash for the PStack `show-me-your-work` shell helper and Node for the Codex mapping helpers. The Windows setup uses GitHub CLI 2.107.0. Restore GitHub and Codex sign-in for your own account through their official flows.

Open the pinned Codex CLI at the checkout root. Trust the project after reviewing its config, then review and trust **Checking Sol routing** in `/hooks`. Exit the initial chat and run `python scripts/run_pstack.py --check`. The engineering launcher refuses to start when this checkout’s hook is missing, disabled, or untrusted.

Start routine work with `python scripts/run_pstack.py`, complex engineering with `python scripts/run_pstack.py --high`, and a separate Astra session with `python scripts/run_pstack.py --principal`. The launcher selects OpenAI and applies the skill catalogue as a session override because Codex 0.177.4 ignores repo-layer skill selectors. The runtime caches the pinned PStack download outside the repo. Check that `/skills` includes `architect`, `swarm`, `arena`, `interrogate`, `show-me-your-work`, `tdd`, `blast-radius`, `benchmark-checklist`, and both verification helpers. Plain repo sessions keep the PStack bundle and native delegation disabled. Keep project scope and the repeatable completion check in the prompt.

Before handing Windows editing work to a worker, verify a read-only shell command and a scoped write in its checkout. On December 14, 2026, authenticated routing passed on the local CLI, but its native Windows sandbox could not provision a shell in the standalone process. Keep the sandbox in place. Verify command execution in a supported Windows Codex environment or the Mac checkout before running unattended writing jobs.

## GitHub and task evidence

### Baseline handoff, December 14, 2026

The owner approved the full client baseline and compact illustrated night direction. The planning checkout was on `codex/repository-setup` at `1d52e38`. Confirm the remote base and setup integration before assigning worktrees. Do not assume the setup changes are on `master`.

The local repository check passed. The managed session could not initialize the CLI's SQLite state, so live hook trust and model availability remain unverified. No worker was dispatched. Rerun preflight on the supported trusted host. Use the separate Astra principal for consequential engineering decisions. No arena, cross-family judgment or blind review has passed. Continue approved local contract work without claiming independent verification.

GitHub CLI could not reach the API here. The private project has not been reconciled. Keep private originals and lab credentials local and attach the planning revision to the import evidence.

### One-time import

For the one-time baseline import, run `python scripts/seed_project.py` for an offline dependency check. After approval and principal review, the coordinator runs `python scripts/seed_project.py --inspect`, compares **all** existing scopes, including drafts, and reconciles overlaps before publishing. With the reviewed inventory unchanged, `python scripts/seed_project.py --publish DIGEST` creates public issues and milestones and adds them to the private project. Replace DIGEST with the inspection output. Owner roles describe work boundaries. Assign a concrete worker and absolute checkout on dispatch.

After a partial import, run `python scripts/seed_project.py --resume ORIGINAL_DIGEST` with the original reviewed digest. The importer checks GitHub's remaining quota, waits for the reported reset if exhausted, validates marked issues and links, and reuses existing board items. If the inventory changed, inspect again and reconcile before publishing with a new digest. The final GitHub CLI read lists all issues and verifies milestones, parents, blockers and status. Repeat just this read with `python scripts/seed_project.py --verify`. Retire the one-time importer, its test, input and these instructions after verification. GitHub then remains the only task list.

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

- One writer owns one branch, worktree, and file scope. The coordinator chooses a verified base SHA from `origin/master`, records ownership, and gives each worker its absolute path. Use `codex/issue-<number>-<lane>` for new agent branches. Confirm `git worktree list`, `git status --short --branch`, and `git rev-parse HEAD` before handing over the checkout.
- Use Codex’s Worktree mode or create worktrees below `~/.codex/worktrees/<name>/ts6-mobile-client`. For a checkout created with `git worktree add`, link it to its Codex thread. Avoid parallel writes in the primary checkout and overlapping file assignments. Keep cross-worker interfaces and integration with the coordinator.
- Workers use a workspace-write sandbox with network access off and approvals disabled. Start a separate scoped session rooted in a writer’s worktree when a parent session’s sandbox cannot write there. The coordinator handles authorized GitHub updates and integration outside worker sessions.
- Review every worker diff. Integrate through a PR against `master`, with `Closes #N` only when the PR completes the issue. Start PRs as drafts. Record independent review and resolve its findings, then verify the merged result. Leave merge to the maintainer. Local agents keep their approved scope when a long run stops or needs new input.
- Before reusing or removing a worktree, confirm its writer has stopped and its changes are committed or otherwise preserved. Remove it with Git from the primary checkout after checking `git status`. Never force-update another worker’s branch or remove their uncommitted work.

The `repository-setup` Actions check validates routing, the setup files, and the hook’s allow/deny behavior. The setup check runs on pull requests and pushes to `master` without GitHub Projects credentials. Add language-specific build, test, or lint gates when there is a real application target. The [verification skill](../.agents/skills/verify-ts6-setup/SKILL.md) explains what evidence to collect now.

## Credentials and recovery

Keep GitHub login in the credential manager. Keep API keys, Apple signing keys, device credentials, `.env` files, and private logs outside agent worktrees. Use narrowly scoped GitHub Actions secrets once a workflow actually needs them. The public repo has GitHub secret scanning and push protection enabled. Review staged files and redacted evidence before publishing them. Keep raw PStack audit trails under ignored `.audit/` or in the local Git common directory.

On resume, check the issue, `git status`, assigned branch and base, last verified commit, and the latest CI result. Use a scoped goal with a clear stop condition for long-running work. Where the desktop or CLI can continue turns, stop on completion, missing credentials, exhausted capacity, or decisions that require a maintainer. Review any requested access to the Git common directory before configuring persistent PStack checkpoints in restricted worktrees.

[Mac handoff](macos-setup.md) · [Codex long-running work](https://learn.chatgpt.com/docs/long-running-work) · [Astra prompting guidance](https://developers.openai.com/api/docs/guides/latest-model#prompting-best-practices)
