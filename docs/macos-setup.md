# macOS handoff

The existing preview is a recovery point. Start [Session 4](sessions.md) only after Windows has verified [shared engine handoff readiness](verification.md#shared-engine-handoff-readiness), recorded the evidence on [#2](https://github.com/auma91/ts6-mobile-client/issues/2) and pushed an updated `docs/MAC_HANDOFF.md`. Check out its named branch and verify the recorded implementation commit is present before running the handoff checks. Preserve outstanding Android issues and open device gates.

Use a trusted clone of the same GitHub repository. Restore Git, Node 24, Python 3.11 or later, GitHub CLI, Codex authorization, and the [existing GitHub Project](https://github.com/users/auma91/projects/4/views/1). Install an Xcode version supported by the Mac and the intended iOS device or simulator. Open Xcode once to finish its first-run setup and confirm `xcodebuild -version` and `xcrun devicectl --version`. Store signing identities in Keychain and provisioning material outside source control.

## Restore PStack

From the clone root, run the full block in your current shell. It checks the pinned local Codex and Bun shims and adds their directory to `PATH` after the repository check passes.

```sh
if (
  npm install --prefix .tools/pstack --no-save --package-lock=false @openai/codex@0.177.4 bun@1.4.5 || {
    printf '%s\n' 'Local npm install failed' >&2
    exit 1
  }
  runtime_bin="$PWD/.tools/pstack/node_modules/.bin"
  if ! codex_version=$("$runtime_bin/codex" --version) || [ "$codex_version" != 'codex-cli 0.177.4' ]; then
    printf '%s\n' 'The local Codex 0.177.4 shim is missing or its version check failed' >&2
    exit 1
  fi
  if ! bun_version=$("$runtime_bin/bun" --version) || [ "$bun_version" != '1.4.5' ]; then
    printf '%s\n' 'The local Bun 1.4.5 shim is missing or its version check failed' >&2
    exit 1
  fi
  printf '%s\n' "$codex_version" "$bun_version"
  python3 scripts/check_repository.py || {
    printf '%s\n' 'scripts/check_repository.py failed' >&2
    exit 1
  }
); then
  export PATH="$PWD/.tools/pstack/node_modules/.bin:$PATH"
else
  false
fi
```

Open the pinned Codex CLI from the repository root. Trust the project and review **Checking Sol routing** in `/hooks`. Run `python3 scripts/run_pstack.py --check`, then start PStack with `python3 scripts/run_pstack.py --high`. Wait for the pinned plugin to load, confirm the expected skills, and repeat routing verification on the new host. Use [model routing](pstack-routing.md) for worker and principal sessions. Resume from the board and remote branches, then recreate worktrees locally as needed.

## Add GStack iOS QA when there is an iOS target

Keep PStack as the engineering workflow. Run GStack `ios-qa` and `ios-design-review` on a runnable Debug app during integration and again during polish. Record device class, OS, scenario, redacted evidence and retest results for both iPhone and iPad against [the release gates](verification.md). Use the upstream macOS guide for Xcode tooling, Developer Mode and local signing. Keep the device bridge Debug-only. Run `ios-clean` and inspect the Release archive for bridge symbols, endpoints and dependencies before distribution. Keep tokens, device identifiers and signing files local.

Keep GStack’s checkout and generated files under ignored `.tools/` so its default workflow catalogue stays outside the project’s Codex skill directory. This sequence stages the release in its own checkout, then exposes only the rendered iOS skills to the app repo. Run it from the app repo root once device QA is needed.

```sh
git clone --branch v1.111.2.0 --depth 1 https://github.com/garrytan/gstack.git .tools/gstack
(cd .tools/gstack && ./setup --host codex --local --pack ios)
for skill in ios-qa ios-fix ios-design-review ios-sync ios-clean; do
  source_dir="$PWD/.tools/gstack/.agents/skills/gstack-$skill"
  test -f "$source_dir/SKILL.md" || break
  target=".agents/skills/gstack-$skill"
  if [ ! -e "$target" ] && [ ! -L "$target" ]; then
    ln -s "$source_dir" "$target"
  fi
done
```

Check `/skills` lists the five new entries before using them. Keep the local links out of commits. If upstream changes its generated paths, inspect the pinned checkout and follow its install guide before linking them.

| Skill | Use |
| --- | --- |
| `ios-qa` | Exercise a flow on a physical device and record what happened |
| `ios-fix` | Reproduce and verify a scoped iOS device fix |
| `ios-design-review` | Compare the app running on a device with Apple interface guidance |
| `ios-sync` | Regenerate the QA bridge when its schema or pinned tooling changes |
| `ios-clean` | Remove QA instrumentation and confirm the release path is clean |

Device pairing, bridge setup, deployment, and Release build verification happen on the Mac after a runnable app exists. For normal app tests begin with the project’s actual Xcode test entry points. Use device QA for behaviors that need the physical hardware.

[GStack installation](https://github.com/garrytan/gstack/blob/v1.111.2.0/docs/install.md) · [GStack iOS setup](https://github.com/garrytan/gstack/blob/v1.111.2.0/docs/howto-ios-testing-with-gstack.md) · [Apple Xcode requirements](https://developer.apple.com/xcode/system-requirements/)
