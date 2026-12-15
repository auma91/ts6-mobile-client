"""Start a project-scoped PStack session after checking the dispatch hook."""

import argparse
from concurrent.futures import Future
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
import time
import tomllib


ROOT = Path(__file__).resolve().parent.parent
HOOKS = Path(".codex/hooks.json")
PREFLIGHT_TIMEOUT = 15
WORKTREE_FILES = (
    Path(".codex/config.toml"), HOOKS, Path(".codex/hooks/require_sol.py"),
    Path(".codex/agents/ts6-sol.toml"), Path(".agents/plugins/marketplace.json"),
)
WRITER_FLAGS = [
    "--config", 'sandbox_mode="workspace-write"',
    "--config", 'approval_policy="never"',
    "--config", "sandbox_workspace_write.writable_roots=[]",
    "--config", "sandbox_workspace_write.network_access=false",
    "--config", "sandbox_workspace_write.exclude_tmpdir_env_var=true",
    "--config", "sandbox_workspace_write.exclude_slash_tmp=true",
]


def read_toml(path):
    with path.open("rb") as stream:
        return tomllib.load(stream)


def git_output(cwd, *arguments):
    try:
        return subprocess.check_output(
            ["git", *arguments], cwd=cwd, stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
        )
    except (OSError, subprocess.CalledProcessError, UnicodeError):
        raise SystemExit("Git could not verify the checkout path.") from None


def git_path(cwd, flag):
    path = Path(git_output(cwd, "rev-parse", "--path-format=absolute", flag).removesuffix("\n"))
    if not path.is_absolute():
        raise SystemExit("Git did not return an absolute checkout path.")
    return path.resolve()


def launch_environment():
    tools = git_path(ROOT, "--git-common-dir").parent / ".tools"
    runtime = tools / "pstack/node_modules"
    cli = runtime / "@openai/codex/bin/codex.js"
    if not cli.is_file():
        raise SystemExit("Restore the pinned Codex and Bun npm tools in the primary checkout first.")
    env = os.environ.copy()
    env["PATH"] = os.pathsep.join((str(runtime / ".bin"), str(tools / "bin"), env.get("PATH", "")))
    env["PSTACK_SESSION_HOOK"] = "off"
    return ["node", str(cli)], env


def linked_worktree(path):
    writer = path.resolve()
    common = git_path(ROOT, "--git-common-dir")
    if common != ROOT / ".git":
        raise SystemExit("Run --worktree from the primary checkout's launcher.")
    registered = {}
    for record in git_output(ROOT, "worktree", "list", "--porcelain", "-z").split("\0\0"):
        if record:
            location, *fields = record.split("\0")
            root = Path(location.removeprefix("worktree "))
            if not location.startswith("worktree ") or not root.is_absolute():
                raise SystemExit("Git returned an invalid worktree list.")
            registered[root.resolve()] = fields
    if next(iter(registered), None) != ROOT:
        raise SystemExit("Git could not verify the primary checkout.")
    if writer == ROOT or writer not in registered or not writer.is_dir():
        raise SystemExit("The selected path must be a registered linked worktree of the primary checkout.")
    if any(field.split(" ", 1)[0] in ("bare", "prunable") for field in registered[writer]):
        raise SystemExit("The selected linked worktree is bare or prunable.")
    if git_path(writer, "--show-toplevel") != writer or git_path(writer, "--git-common-dir") != common:
        raise SystemExit("The selected worktree does not resolve to the same Git checkout.")
    return writer


def matching_worktree_files(writer):
    reviewed = {}
    for relative in WORKTREE_FILES:
        primary_file, writer_file = ROOT / relative, writer / relative
        try:
            if primary_file.resolve() == primary_file and writer_file.resolve() == writer_file:
                # Git for Windows may check out LF in one root and CRLF in the other.
                content = primary_file.read_bytes().replace(b"\r\n", b"\n")
                linked = writer_file.read_bytes().replace(b"\r\n", b"\n")
                if b"\r" not in content and linked == content:
                    reviewed[relative] = content
                    continue
        except OSError:
            pass
        raise SystemExit(f"Cannot verify linked worktree parity for {relative.as_posix()}.")
    return reviewed


def session_flags(config, *, principal=False, astra_code=False):
    marketplace = json.loads((ROOT / ".agents/plugins/marketplace.json").read_text(encoding="utf-8"))
    plugin = f"pstack@{marketplace['name']}"
    entries = [
        "{name=" + json.dumps(rule["name"]) + ",enabled=false}"
        for rule in config["skills"]["config"] if rule["enabled"] is False
    ]
    return [
        "--config", 'model_provider="openai"',
        "--config", "agents.enabled=false" if astra_code else "agents.enabled=true",
        # The default checkout stays compatible with already running worktrees.
        *(["--config", "agents.max_threads=8"] if principal and sys.platform == "win32" else []),
        "--config", f"plugins.{plugin}.enabled=true",
        "--config", "skills.config=[" + ",".join(entries) + "]",
    ]


def hook_status(data, cwd, trusted_sources):
    matching = []
    for entry in data:
        if not isinstance(entry, dict) or entry.get("error") or entry.get("errors"):
            raise ValueError("hooks/list reported a checkout error")
        if "cwd" in entry and Path(entry["cwd"]).resolve() != cwd:
            raise ValueError("hooks/list returned a different checkout")
        hooks = entry.get("hooks")
        if not isinstance(hooks, list) or any(not isinstance(hook, dict) for hook in hooks):
            raise ValueError("hooks/list returned malformed hooks")
        matching.extend(hook for hook in hooks if hook.get("statusMessage") == "Checking Sol routing")
    if not matching:
        return "missing"
    for hook in matching:
        source = Path(hook["sourcePath"])
        if not source.is_absolute():
            raise ValueError("hooks/list returned a relative hook source")
        if source not in trusted_sources or source.resolve() != source:
            return "source mismatch"
    if len(matching) != 1:
        raise ValueError("hooks/list returned ambiguous Sol dispatch hooks")
    hook = matching[0]
    if not isinstance(hook.get("enabled"), bool):
        raise ValueError("hooks/list returned malformed hook status")
    if not hook["enabled"]:
        return "disabled"
    if not isinstance(hook.get("trustStatus"), str):
        raise ValueError("hooks/list returned malformed hook trust")
    return "trusted" if hook["trustStatus"] == "trusted" else "untrusted"


def collect_preflight(stdout, cwd, trusted_sources, outcome):
    try:
        with stdout:
            pending = {1: "initialize", 2: "hooks/list", 3: "model/list"}
            results = {}
            for line in stdout:
                reply = json.loads(line)
                method = pending.pop(reply.get("id"), None)
                if method is None:
                    continue
                result = reply.get("result")
                if "error" in reply or not isinstance(result, dict) or result.get("error") or result.get("errors"):
                    raise ValueError(f"{method} did not return a successful result")
                if method != "initialize":
                    if not isinstance(result.get("data"), list):
                        raise ValueError(f"{method} returned malformed data")
                    results[method] = result["data"]
                if not pending:
                    break
        if pending:
            raise ValueError("Codex app server closed before completing preflight")
        status = hook_status(results["hooks/list"], cwd, trusted_sources)
        available = {entry["model"]: entry.get("supportedReasoningEfforts") for entry in results["model/list"]}
    except Exception as error:
        outcome.set_exception(error)
    else:
        outcome.set_result((status, available))


def preflight(command, env, *, cwd=None, trusted_sources=None):
    cwd = ROOT if cwd is None else cwd
    if trusted_sources is None:
        trusted_sources = {cwd / HOOKS}
    try:
        process = subprocess.Popen(
            command + ["app-server", "--strict-config", "--listen", "stdio://"], cwd=cwd, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
        )
        deadline = time.monotonic() + PREFLIGHT_TIMEOUT
        try:
            with process.stdin:
                # A wrapper's child can keep stdout open even after the wrapper is killed.
                # The daemon owns the pipe so the caller never has to join it or close a blocked read.
                outcome = Future()
                reader = threading.Thread(
                    target=collect_preflight, args=(process.stdout, cwd, trusted_sources, outcome), daemon=True,
                )
                try:
                    reader.start()
                except RuntimeError:
                    process.stdout.close()
                    raise
                for message in (
                    {"id": 1, "method": "initialize", "params": {"clientInfo": {
                        "name": "ts6-pstack-launcher", "version": "1.0.0",
                    }, "capabilities": {"experimentalApi": True}}},
                    {"method": "initialized"},
                    {"id": 2, "method": "hooks/list", "params": {"cwds": [str(cwd)]}},
                    {"id": 3, "method": "model/list", "params": {"limit": 100, "includeHidden": False}},
                ):
                    process.stdin.write(json.dumps(message) + "\n")
                process.stdin.flush()
                try:
                    return outcome.result(timeout=max(0, deadline - time.monotonic()))
                except TimeoutError:
                    raise ValueError("Codex app server timed out before completing preflight") from None
        finally:
            process.kill()
            process.wait(timeout=1)
    except (OSError, ValueError, KeyError, AttributeError, TypeError, RuntimeError, subprocess.TimeoutExpired) as error:
        detail = str(error) if type(error) is ValueError else "invalid response or app server startup failure"
        raise SystemExit(
            f"Codex preflight is unverified. {detail}. Check CLI startup and local state access."
        ) from None


def require_preflight(command, env, cwd, requirements, *, trusted_sources=None):
    status, available = preflight(command, env, cwd=cwd, trusted_sources=trusted_sources)
    if status == "source mismatch":
        raise SystemExit("Sol dispatch hook source mismatch. Run the launcher from the trusted primary checkout.")
    if status != "trusted":
        raise SystemExit(f"Sol dispatch hook is {status}. Check 'Checking Sol routing' in Codex /hooks for this checkout.")
    for model, effort in requirements.items():
        if model not in available:
            raise SystemExit(f"{model} is absent from the OpenAI model catalog for this session. PStack was not started.")
        options = available[model]
        if effort is not None and (not isinstance(options, list) or not any(
            isinstance(option, dict) and option.get("reasoningEffort") == effort for option in options
        )):
            raise SystemExit(
                f"{model} does not advertise {effort} reasoning effort in the OpenAI model catalog. PStack was not started."
            )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--high", action="store_true", help="Start a high-effort Sol engineering session")
    mode.add_argument("--principal", action="store_true", help="Start a separate GPT-6.3 Astra principal session")
    mode.add_argument("--astra-code", action="store_true",
                      help="Windows-only Astra High coding slot. Requires --worktree and disables delegation.")
    parser.add_argument("--check", action="store_true",
                        help="Check hook trust and model availability without starting a model session")
    parser.add_argument("--worktree", type=Path,
                        help="Use a registered linked checkout for a restricted writer. Defaults to High on Windows.")
    args = parser.parse_args()
    if args.astra_code and sys.platform != "win32":
        parser.error("--astra-code is only supported on Windows")
    if args.worktree and args.principal:
        parser.error("--worktree is for restricted writers")
    if args.astra_code and not args.worktree:
        parser.error("--astra-code requires a registered --worktree")
    writer = linked_worktree(args.worktree) if args.worktree else None
    reviewed = matching_worktree_files(writer) if writer else None
    runtime, env = launch_environment()
    config = read_toml(ROOT / ".codex/config.toml")
    sol = config["agents"]["default_subagent_model"]
    role = read_toml(ROOT / ".codex/agents/ts6-sol.toml")
    if (
        sol not in ("gpt-6.2-sol", "gpt-6.3-sol") or role["model"] != sol or config["model"] != sol
        or role["name"] != "ts6-sol" or "model_reasoning_effort" in role
    ):
        raise SystemExit("The project configuration and worker role must pin the same supported Sol model.")
    scoped = runtime + session_flags(config, principal=args.principal, astra_code=args.astra_code)
    model = "gpt-6.3-astra" if args.principal or args.astra_code else sol
    windows_writer = writer is not None and sys.platform == "win32"
    effort = "high" if args.high or args.principal or args.astra_code or windows_writer else "medium"
    requirements = {sol: None, model: effort}
    preflight_command = runtime + ["--config", 'model_provider="openai"']
    require_preflight(preflight_command, env, ROOT, requirements)
    if writer:
        require_preflight(
            preflight_command + WRITER_FLAGS, env, writer, requirements,
            trusted_sources={ROOT / HOOKS, writer / HOOKS},
        )
        if matching_worktree_files(writer) != reviewed:
            raise SystemExit("Reviewed worktree files changed during preflight. Retry from the primary checkout.")
    if args.check:
        checkout = "both checkouts" if writer else "this checkout"
        verified_model = f"{model} with High reasoning" if effort == "high" else model
        print(f"Sol dispatch hook is trusted for {checkout} and {verified_model} is available.")
        return
    if writer is None and git_path(ROOT, "--git-common-dir") != ROOT / ".git":
        raise SystemExit("Start the linked writer with --worktree from the primary checkout.")
    # Keep the CLI selection and the app-server's effective config aligned.
    command = scoped + ["--model", model, "--config", f'model="{model}"',
                        "--config", f'model_reasoning_effort="{effort}"']
    if writer:
        command += WRITER_FLAGS
    raise SystemExit(subprocess.call(command, cwd=writer or ROOT, env=env))


if __name__ == "__main__":
    main()
