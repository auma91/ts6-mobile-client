"""Verify the checked-in repository setup without a GitHub login or a model call."""

import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib
from unittest.mock import patch

import run_pstack


ROOT = Path(__file__).resolve().parent.parent


def check(condition, message):
    if not condition:
        raise SystemExit(f"Setup check failed: {message}")


def read_toml(path):
    with (ROOT / path).open("rb") as stream:
        return tomllib.load(stream)


def check_routing():
    config = read_toml(".codex/config.toml")
    agents = config["agents"]
    model = agents["default_subagent_model"]
    role = read_toml(".codex/agents/ts6-sol.toml")
    check(model in ("gpt-6.2-sol", "gpt-6.3-sol"), "worker must use a supported Sol generation")
    check(config["model"] == role["model"] == model and role["name"] == "ts6-sol", "the runtime and worker pin must agree")
    check("model_reasoning_effort" not in role, "the worker role must preserve explicit dispatch effort")
    check(config["model_reasoning_effort"] == agents["default_subagent_reasoning_effort"] == "medium", "routine effort")
    check(config["sandbox_mode"] == "workspace-write" and config["sandbox_workspace_write"]["network_access"] is False, "restricted worker sandbox")
    check(agents["enabled"] is False, "plain repo sessions must not enable unguarded delegation")
    check(1 <= agents["max_threads"] <= 4 and 1 <= agents["max_depth"] <= 2, "bounded worker fan-out")

    manifest = json.loads((ROOT / ".agents/plugins/marketplace.json").read_text(encoding="utf-8"))
    pstack = next(entry for entry in manifest["plugins"] if entry["name"] == "pstack")
    source = pstack["source"]
    check(source["url"] == "https://github.com/michael-denyer/pstack-claude.git" and re.fullmatch(r"[a-f0-9]{40}", source["sha"]), "pinned PStack source")
    plugin = config["plugins"][f"pstack@{manifest['name']}"]
    required = {"architect", "swarm", "arena", "interrogate", "show-me-your-work", "tdd", "blast-radius", "benchmark-checklist", "create-verification-skill", "maintain-verification-skill", "poteto-mode"}
    disabled = {rule["name"] for rule in config["skills"]["config"] if rule["enabled"] is False}
    check(plugin["enabled"] is False, "PStack starts only through the scoped session launcher")
    check(all(f"pstack:{name}" not in disabled for name in required), "required PStack skills are selectable")
    check({"pstack:setup-pstack", "pstack:automate-me", "pstack:babysit"} <= disabled, "unrelated workflows are disabled by the launcher")

    hooks = json.loads((ROOT / ".codex/hooks.json").read_text(encoding="utf-8"))
    guard = next(group for group in hooks["hooks"]["PreToolUse"] if re.search(group["matcher"], "spawn_agent"))
    check(re.search(guard["matcher"], "collaborationspawn_agent"), "namespaced spawn dispatch also uses the hook")
    check(any(all(".codex/hooks/require_sol.py" in entry[key] for key in ("command", "commandWindows")) for entry in guard["hooks"]), "Windows and macOS hook commands")
    return model


def check_hook(model):
    without_fork = {"agent_type": "ts6-sol", "model": model, "reasoning_effort": "medium"}
    allowed = {**without_fork, "fork_turns": "none"}
    cases = (
        ("routine", allowed, False),
        ("complex", {**allowed, "reasoning_effort": "high"}, False),
        ("missing model", {"agent_type": "ts6-sol", "reasoning_effort": "medium", "fork_turns": "none"}, True),
        ("Astra fallback", {**allowed, "model": "gpt-6.3-astra"}, True),
        ("parent inheritance", {**allowed, "model": "inherit-parent"}, True),
        ("alternate agent role", {**allowed, "agent_type": "default"}, True),
        ("missing effort", {"agent_type": "ts6-sol", "model": model, "fork_turns": "none"}, True),
        ("low effort", {**allowed, "reasoning_effort": "low"}, True),
        ("different provider", {**allowed, "model_provider": "other"}, True),
        ("missing fork mode", without_fork, True),
        ("null fork mode", {**allowed, "fork_turns": None}, True),
        ("partial fork mode", {**allowed, "fork_turns": "partial"}, True),
        ("full-history fork", {**allowed, "fork_turns": "all"}, True),
        ("conflicting context fork", {**allowed, "fork_context": True}, True),
        ("malformed input", [], True),
    )
    for name, arguments, blocked in cases:
        run = subprocess.run(
            [sys.executable, str(ROOT / ".codex/hooks/require_sol.py")],
            input=json.dumps({"tool_input": arguments}), text=True, capture_output=True, check=True,
        )
        denied = json.loads(run.stdout).get("hookSpecificOutput", {}).get("permissionDecision") == "deny"
        check(denied == blocked, name)


def check_launcher_path():
    with TemporaryDirectory(dir=ROOT) as directory:
        common_dir = Path(directory) / "primary checkout \u96ea" / ".git"
        cli = common_dir.parent / ".tools/pstack/node_modules/@openai/codex/bin/codex.js"
        cli.parent.mkdir(parents=True)
        cli.touch()

        def git_output(_command, **options):
            # Git emits UTF-8 even when Python's default text encoding is CP1252.
            if options.get("text") and options.get("encoding") is None:
                options["encoding"] = "cp1252"
            return subprocess.run(
                [sys.executable, "-c", "import sys; sys.stdout.buffer.write((sys.argv[1] + '\\n').encode('utf-8'))",
                 str(common_dir)], capture_output=True, check=True, **options,
            ).stdout

        with patch.object(run_pstack.subprocess, "check_output", side_effect=git_output):
            command, _ = run_pstack.launch_environment()
        check(command == ["node", str(cli)], "launcher resolves the UTF-8 Git common directory")


def check_repository_files():
    for path in (
        "AGENTS.md", "README.md", "BACKLOG.md", "docs/pstack-routing.md", "docs/engineering-setup.md",
        "docs/macos-setup.md", "scripts/run_pstack.py", ".agents/skills/verify-ts6-setup/SKILL.md", ".github/ISSUE_TEMPLATE/epic.yml",
        ".github/ISSUE_TEMPLATE/work-item.yml",
    ):
        check((ROOT / path).is_file(), f"missing {path}")
    backlog = (ROOT / "BACKLOG.md").read_text(encoding="utf-8")
    check("https://github.com/users/auma91/projects/4" in backlog, "the authoritative GitHub Project link")
    for path in (".tools/gh.exe", ".audit/issue-1.tsv", ".env.local", "example-signing.p8"):
        result = subprocess.run(["git", "check-ignore", "--quiet", "--", path], cwd=ROOT)
        check(result.returncode == 0, f"{path} must be ignored")


if __name__ == "__main__":
    check_hook(check_routing())
    check_launcher_path()
    check_repository_files()
    print("Repository configuration, Sol guard cases, launcher path, board link, and local-file exclusions verified.")
