"""Start a project-scoped PStack session after checking the dispatch hook."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import threading
import tomllib


ROOT = Path(__file__).resolve().parent.parent


def read_toml(path):
    with path.open("rb") as stream:
        return tomllib.load(stream)


def launch_environment():
    common_dir = subprocess.check_output(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=ROOT, text=True, encoding="utf-8",
    ).strip()
    tools = Path(common_dir).parent / ".tools"
    runtime = tools / "pstack/node_modules"
    cli = runtime / "@openai/codex/bin/codex.js"
    if not cli.is_file():
        raise SystemExit("Restore the pinned Codex and Bun npm tools in the primary checkout first.")
    env = os.environ.copy()
    env["PATH"] = os.pathsep.join((str(runtime / ".bin"), str(tools / "bin"), env.get("PATH", "")))
    env["PSTACK_SESSION_HOOK"] = "off"
    return ["node", str(cli)], env


def session_flags(config):
    marketplace = json.loads((ROOT / ".agents/plugins/marketplace.json").read_text(encoding="utf-8"))
    plugin = f"pstack@{marketplace['name']}"
    entries = [
        "{name=" + json.dumps(rule["name"]) + ",enabled=false}"
        for rule in config["skills"]["config"] if rule["enabled"] is False
    ]
    return [
        "--config", 'model_provider="openai"',
        "--config", "agents.enabled=true",
        "--config", f"plugins.{plugin}.enabled=true",
        "--config", "skills.config=[" + ",".join(entries) + "]",
    ]


def preflight(command, env):
    expected = ROOT / ".codex/hooks.json"
    with subprocess.Popen(
        command + ["app-server", "--strict-config", "--listen", "stdio://"], cwd=ROOT, env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
    ) as process:
        timer = threading.Timer(15, process.kill)
        timer.start()
        try:
            status = "missing"
            available = set()
            pending = {2, 3}
            for message in (
                {"id": 1, "method": "initialize", "params": {"clientInfo": {
                    "name": "ts6-pstack-launcher", "version": "1.0.0",
                }, "capabilities": {"experimentalApi": True}}},
                {"method": "initialized"},
                {"id": 2, "method": "hooks/list", "params": {"cwds": [str(ROOT)]}},
                {"id": 3, "method": "model/list", "params": {"limit": 100, "includeHidden": False}},
            ):
                process.stdin.write(json.dumps(message) + "\n")
            process.stdin.flush()
            for line in process.stdout:
                reply = json.loads(line)
                request_id = reply.get("id")
                if request_id == 2:
                    hooks = (hook for entry in reply.get("result", {}).get("data", []) for hook in entry["hooks"])
                    for hook in hooks:
                        if (hook.get("statusMessage") == "Checking Sol routing"
                                and hook.get("enabled") and Path(hook["sourcePath"]).resolve() == expected.resolve()):
                            status = hook["trustStatus"]
                            break
                elif request_id == 3:
                    available = {entry.get("model") for entry in reply.get("result", {}).get("data", [])}
                pending.discard(request_id)
                if not pending:
                    break
            if pending:
                raise SystemExit(
                    "Codex app server did not complete its preflight. Hook trust and model availability "
                    "are unverified. Check CLI startup and local state access before changing hook trust."
                )
            return status, available
        finally:
            timer.cancel()
            process.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--high", action="store_true", help="Start a high-effort Sol engineering session")
    mode.add_argument("--principal", action="store_true", help="Start a separate GPT-6.3 Astra principal session")
    parser.add_argument("--check", action="store_true", help="Check hook trust without starting a model session")
    args = parser.parse_args()
    runtime, env = launch_environment()
    config = read_toml(ROOT / ".codex/config.toml")
    sol = config["agents"]["default_subagent_model"]
    scoped = runtime + session_flags(config)
    model = "gpt-6.3-astra" if args.principal else sol
    status, available = preflight(runtime + ["--config", 'model_provider="openai"'], env)
    if status != "trusted":
        raise SystemExit(f"Sol dispatch hook is {status}. Review and trust 'Checking Sol routing' in this checkout's Codex /hooks before launching PStack.")
    for required in dict.fromkeys((sol, model)):
        if required not in available:
            raise SystemExit(f"{required} is absent from the OpenAI model catalog for this session. PStack was not started.")
    if args.check:
        print(f"Sol dispatch hook is trusted for this checkout and {sol} is available.")
        return
    effort = "high" if args.high or args.principal else "medium"
    command = scoped + ["--model", model, "--config", f'model_reasoning_effort="{effort}"']
    raise SystemExit(subprocess.call(command, cwd=ROOT, env=env))


if __name__ == "__main__":
    main()
