"""Verify the checked-in repository setup without a GitHub login or a model call."""

from concurrent.futures import ThreadPoolExecutor
from io import StringIO
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import tomllib
from unittest.mock import MagicMock, patch

import run_pstack
from design_tokens import check_tokens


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
    check(
        config["sandbox_mode"] == "workspace-write" and config["approval_policy"] == "never"
        and config["sandbox_workspace_write"]["network_access"] is False, "restricted worker sandbox",
    )
    check(agents["enabled"] is False, "plain repo sessions must not enable unguarded delegation")
    check(1 <= agents["max_threads"] <= 4 and 1 <= agents["max_depth"] <= 2, "bounded worker fan-out")
    for platform in ("win32", "linux"):
        with patch.object(sys, "platform", platform):
            for principal in (False, True):
                flags = run_pstack.session_flags(config, principal=principal)
                thread_flags = [flag for flag in flags if flag.startswith("agents.max_threads=")]
                expected = ["agents.max_threads=8"] if platform == "win32" and principal else []
                check(thread_flags == expected, f"{platform} thread limit with principal={principal}")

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
            options.pop("stderr", None)
            if options.get("text") and options.get("encoding") is None:
                options["encoding"] = "cp1252"
            return subprocess.run(
                [sys.executable, "-c", "import sys; sys.stdout.buffer.write((sys.argv[1] + '\\n').encode('utf-8'))",
                 str(common_dir)], capture_output=True, check=True, **options,
            ).stdout

        with patch.object(run_pstack.subprocess, "check_output", side_effect=git_output):
            command, _ = run_pstack.launch_environment()
        check(command == ["node", str(cli)], "launcher resolves the UTF-8 Git common directory")


def check_windows_bootstrap():
    if sys.platform != "win32":
        return
    document = (ROOT / "docs/engineering-setup.md").read_text(encoding="utf-8")
    bootstrap = document.split("```powershell\n", 1)[1].split("\n```", 1)[0]
    script = """
$env:Path = $env:TS6_TEST_SHIMS
$originalPath = $env:Path
$originalEncoding = [Console]::OutputEncoding
$originalErrorAction = $ErrorActionPreference
$codePage = [int]$env:TS6_TEST_CODE_PAGE
[Console]::OutputEncoding = [System.Text.Encoding]::GetEncoding($codePage)
try {
    try {
        . {
""" + bootstrap + """
        }
    } catch {
        $failure = $_
    }
    if ([Console]::OutputEncoding.CodePage -ne $codePage) { throw 'Bootstrap changed console encoding' }
    if ($ErrorActionPreference -ne $originalErrorAction) { throw 'Bootstrap changed error handling' }
    $expectedPath = if ($failure) { $originalPath } else { "$env:TS6_TEST_BIN;$originalPath" }
    if ($env:Path -cne $expectedPath) { throw 'Bootstrap set an unexpected PATH' }
    if ($failure) { throw $failure }
} finally {
    [Console]::OutputEncoding = $originalEncoding
}
"""
    fake_command = """
import os
from pathlib import Path
import sys

command, *args = sys.argv[1:]
with open(os.environ['TS6_TEST_TRACE'], 'a', encoding='ascii') as trace:
    print(command, file=trace)
if command == 'git':
    assert args == ['rev-parse', '--path-format=absolute', '--git-common-dir'], args
    sys.stdout.buffer.write(os.environ['TS6_TEST_COMMON'].encode('utf-8') + b'\\n')
elif command == 'npm':
    runtime = Path(os.environ['TS6_TEST_COMMON']).parent / '.tools/pstack'
    assert args == ['install', '--prefix', str(runtime), '--no-save', '--package-lock=false',
                    '@openai/codex@0.177.4', 'bun@1.4.5'], args
elif command == 'python':
    assert args == ['scripts/check_repository.py'], args
else:
    assert args == ['--version'], args
    if command == 'codex-local':
        print('synthetic Codex warning', file=sys.stderr)
    print(os.environ['TS6_TEST_CODEX_VERSION'] if command == 'codex-local' else {
        'bun-local': os.environ['TS6_TEST_BUN_VERSION'], 'gh': 'gh version 2.107.0',
        'codex-global': 'codex-cli 0.177.4', 'bun-global': '1.4.5',
    }[command])
sys.exit(17 if command == os.environ['TS6_TEST_FAIL'] else 0)
"""
    with TemporaryDirectory(dir=ROOT) as directory:
        fixture = Path(directory)
        (fixture / "T missing \u96ea" / ".tools/pstack/node_modules/.bin").mkdir(parents=True)
        script_path = fixture / "check-bootstrap.ps1"
        script_path.write_text(script, encoding="utf-8-sig")
        command_path = fixture / "mock-command.py"
        command_path.write_text(fake_command, encoding="utf-8")
        env = {
            **os.environ, "TS6_TEST_PYTHON": sys.executable, "TS6_TEST_COMMAND": str(command_path),
            "TS6_TEST_CODE_PAGE": "1252",
            "TS6_TEST_CODEX_VERSION": "codex-cli 0.177.4", "TS6_TEST_BUN_VERSION": "1.4.5",
        }
        steps = "git npm codex-local bun-local gh python".split()
        missing_common = fixture / "[TS6] missing \u96ea" / ".git"
        cases = (
            ("stale shims after failed install", "npm", 2, "npm install", {"CODEX_VERSION": "codex-cli 0.163.0"}),
            ("Git failure", "git", 1, "Run inside the Git checkout", {"CODE_PAGE": "437"}),
            ("missing runtime directory", "", 2, "Missing the local npm runtime directory", {"COMMON": str(missing_common)}),
            ("Codex verification failure", "codex-local", 3, "Codex 0.177.4", {}),
            ("Bun verification failure", "bun-local", 4, "Bun 1.4.5", {}),
            ("wrong Codex version", "", 3, "Codex 0.177.4", {"CODEX_VERSION": "codex-cli 0.177.40"}),
            ("wrong Bun version", "", 4, "Bun 1.4.5", {"BUN_VERSION": "1.4.50"}),
            ("GitHub CLI failure", "gh", 5, "gh --version", {}),
            ("repository verification failure", "python", 6, "scripts/check_repository.py", {}),
            ("happy path CP1252", "", 6, "", {}),
            ("happy path CP437", "", 6, "", {"CODE_PAGE": "437"}),
        )

        def run_case(index, name, fail, count, error, overrides, missing=None):
            # Each shell owns its console, command shims, working tree and trace.
            root = fixture / str(index)
            primary = root / "[TS6] checkout \u96ea"
            runtime_bin = primary / ".tools/pstack/node_modules/.bin"
            runtime_bin.mkdir(parents=True)
            shims = root / "global shims"
            shims.mkdir()
            commands = {
                **{command: shims / f"{command}.cmd" for command in ("git", "npm", "gh", "python")},
                **{f"{tool}-global": shims / f"{tool}.cmd" for tool in ("codex", "bun")},
                **{f"{tool}-local": runtime_bin / f"{tool}.cmd" for tool in ("codex", "bun")},
            }
            for command, path in commands.items():
                if command != missing:
                    path.write_text(f'@echo off\n"%TS6_TEST_PYTHON%" -I "%TS6_TEST_COMMAND%" {command} %*\n',
                                    encoding="ascii")
            trace = root / "trace.txt"
            trace.write_text("", encoding="ascii")
            result = subprocess.run(
                ["powershell", "-NoProfile", "-NonInteractive", "-File", str(script_path)],
                env={**env, "TS6_TEST_FAIL": fail, "TS6_TEST_COMMON": str(primary / ".git"),
                     "TS6_TEST_BIN": str(runtime_bin), "TS6_TEST_SHIMS": str(shims), "TS6_TEST_TRACE": str(trace),
                     **{f"TS6_TEST_{key}": value for key, value in overrides.items()}},
                creationflags=subprocess.CREATE_NO_WINDOW,
                cwd=primary, capture_output=True, text=True, errors="replace",
            )
            calls = trace.read_text(encoding="ascii").splitlines()
            check(calls == steps[:count], f"{name} ran {calls}, expected {steps[:count]}")
            check((result.returncode == 0) == (not error) and error in result.stderr,
                  f"{name} exited {result.returncode}: {result.stderr.strip() or result.stdout.strip()}")

        missing_cases = (
            ("git", 0, "git"), ("npm", 1, "npm.cmd"), ("codex-local", 2, "Codex 0.177.4"),
            ("bun-local", 3, "Bun 1.4.5"), ("gh", 4, "gh"), ("python", 5, "python"),
        )
        with ThreadPoolExecutor(max_workers=3) as pool:
            futures = [pool.submit(run_case, i, *case) for i, case in enumerate(cases)]
            for i, (command, count, error) in enumerate(missing_cases, start=len(cases)):
                futures.append(pool.submit(run_case, i, f"missing {command}", "", count, error, {}, command))
            for future in futures:
                future.result()


def check_portable_bootstrap():
    document = (ROOT / "docs/macos-setup.md").read_text(encoding="utf-8")
    bootstrap = document.split("```sh\n", 1)[1].split("\n```", 1)[0]
    driver = """\
export TS6_TEST_FAIL="$1" TS6_TEST_CODEX_VERSION="$2" TS6_TEST_BUN_VERSION="$3"
original_path="$PWD/global shims"
export PATH="$original_path"
""" + bootstrap + r"""
status=$?
expected_path="$original_path"
if [ "$status" -eq 0 ]; then
    expected_path="$PWD/.tools/pstack/node_modules/.bin:$original_path"
fi
if [ "$PATH" != "$expected_path" ]; then
    printf '%s\n' 'Bootstrap set an unexpected PATH' >&2
    exit 99
fi
exit "$status"
"""
    with TemporaryDirectory(dir=ROOT) as directory:
        fixture = Path(directory)
        global_bin = fixture / "global shims"
        runtime_bin = fixture / ".tools/pstack/node_modules/.bin"
        global_bin.mkdir()
        runtime_bin.mkdir(parents=True)
        (fixture / "bootstrap.sh").write_bytes(driver.encode("utf-8"))
        shims = {
            global_bin / "npm": ("npm", '[ "$*" = "install --prefix .tools/pstack --no-save --package-lock=false '
                                 '@openai/codex@0.177.4 bun@1.4.5" ] || exit 2'),
            global_bin / "python3": ("python3", '[ "$*" = "scripts/check_repository.py" ] || exit 2'),
            global_bin / "codex": ("codex-global", "exit 2"),
            global_bin / "bun": ("bun-global", "exit 2"),
            runtime_bin / "codex": ("codex-local", 'printf "%s\\n" "$TS6_TEST_CODEX_VERSION"'),
            runtime_bin / "bun": ("bun-local", 'printf "%s\\n" "$TS6_TEST_BUN_VERSION"'),
        }
        for path, (name, body) in shims.items():
            script = f"#!/bin/sh\nprintf '%s\\n' '{name}' >> trace\n{body}\n[ \"$TS6_TEST_FAIL\" != '{name}' ]\n"
            path.write_bytes(script.encode("ascii"))
            path.chmod(0o755)

        trace = fixture / "trace"
        steps = ["npm", "codex-local", "bun-local", "python3"]

        def run_case(name, count, error="", *, fail="", codex="codex-cli 0.177.4", bun="1.4.5"):
            trace.write_text("", encoding="ascii")
            result = subprocess.run(
                ["sh", "bootstrap.sh", fail, codex, bun], cwd=fixture,
                capture_output=True, text=True, timeout=10,
            )
            calls = trace.read_text(encoding="ascii").splitlines()
            check(calls == steps[:count], f"{name} ran {calls}, expected {steps[:count]}")
            check(result.returncode == bool(error) and error in result.stderr,
                  f"{name} exited {result.returncode}: {result.stderr.strip() or result.stdout.strip()}")

        run_case("portable stale shims after failed install", 1, "npm install", fail="npm")
        run_case("portable wrong Codex version", 2, "Codex 0.177.4", codex="codex-cli 0.177.40")
        run_case("portable wrong Bun version", 3, "Bun 1.4.5", bun="1.4.50")
        run_case("portable Codex version command failure", 2, "Codex 0.177.4", fail="codex-local")
        run_case("portable Bun version command failure", 3, "Bun 1.4.5", fail="bun-local")
        run_case("portable repository verification failure", 4, "scripts/check_repository.py", fail="python3")
        run_case("portable happy path", 4)
        for tool, count, error in (("codex", 1, "Codex 0.177.4"), ("bun", 2, "Bun 1.4.5")):
            shim = runtime_bin / tool
            disabled = shim.with_suffix(".disabled")
            shim.rename(disabled)
            run_case(f"portable missing {tool}", count, error)
            disabled.rename(shim)


def check_launcher_preflight():
    expected = ROOT / ".codex/hooks.json"
    hook = {
        "statusMessage": "Checking Sol routing", "sourcePath": str(expected),
        "enabled": True, "trustStatus": "trusted",
    }
    cases = (
        ("trusted", {"result": {"data": [{"hooks": [hook]}]}}),
        ("missing", {"result": {"data": [{"hooks": []}]}}),
        ("source mismatch", {"result": {"data": [{"hooks": [{**hook, "sourcePath": str(ROOT / "other/hooks.json")}]}]}}),
        ("unverified", {"error": {"code": -32603, "message": "synthetic hooks/list failure"}}),
        ("unverified", {"result": {"data": [{"hooks": "malformed"}]}}),
        ("unverified", {"result": {"data": [{"hooks": [], "errors": ["checkout unavailable"]}]}}),
        ("disabled", {"result": {"data": [{"hooks": [{**hook, "enabled": False}]}]}}),
        ("untrusted", {"result": {"data": [{"hooks": [{**hook, "trustStatus": "untrusted"}]}]}}),
    )
    efforts = [{"reasoningEffort": "medium", "description": "Synthetic Medium"},
               {"reasoningEffort": "high", "description": "Synthetic High"}]
    catalog = [{"model": "gpt-6.2-sol", "supportedReasoningEfforts": efforts},
               {"model": "gpt-6.3-astra", "defaultReasoningEffort": "high"}]
    for status, response in cases:
        process = MagicMock()
        process.stdin = StringIO()
        process.stdout = StringIO("\n".join((
            json.dumps({"id": 1, "result": {}}),
            json.dumps({"id": 2, **response}),
            json.dumps({"id": 3, "result": {"data": catalog}}),
        )))
        with patch.object(run_pstack.subprocess, "Popen", return_value=process):
            try:
                actual, available = run_pstack.preflight(["synthetic-runtime"], {})
            except SystemExit as error:
                check(status == "unverified" and "preflight is unverified" in str(error),
                      f"hook preflight expected {status}, got {error}")
            else:
                check(available == {"gpt-6.2-sol": efforts, "gpt-6.3-astra": None},
                      "preflight retains explicit effort options from the model catalog")
                check(status == actual, f"hook preflight expected {status}, got {actual}")
        check(process.stdin.closed, "preflight closes its input")
    linked = ROOT / "synthetic writer"
    sources = {expected, linked / ".codex/hooks.json"}
    check(run_pstack.hook_status([{"hooks": [hook]}], linked, sources) == "trusted",
          "linked checkout can use the verified primary hook")
    other_hook = {**hook, "sourcePath": str(linked / "other/hooks.json")}
    check(run_pstack.hook_status([{"hooks": [hook, other_hook]}], linked, sources) == "source mismatch",
          "the verified primary hook does not excuse an unexpected dispatch source")


def check_preflight_timeout():
    timeout = 1
    with TemporaryDirectory(dir=ROOT) as directory:
        ready = Path(directory) / "child-started"
        wrapper = (
            "import pathlib, subprocess, sys\n"
            "child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(3)'], stdout=sys.stdout)\n"
            "pathlib.Path(sys.argv[1]).touch()\n"
            "child.wait()\n"
        )
        with patch.object(run_pstack, "PREFLIGHT_TIMEOUT", timeout):
            started = time.monotonic()
            try:
                run_pstack.preflight([sys.executable, "-c", wrapper, str(ready)], os.environ.copy())
            except SystemExit as error:
                check("preflight is unverified" in str(error) and "timed out" in str(error),
                      f"inherited pipe should fail closed on timeout, got {error}")
            else:
                check(False, "preflight accepted a wrapper that never answered")
            elapsed = time.monotonic() - started
        check(ready.is_file(), "the synthetic wrapper started its stdout-holding child")
        check(elapsed < 2.5, f"inherited stdout kept preflight blocked for {elapsed:.2f}s with a {timeout}s timeout")


def check_linked_launcher():
    with TemporaryDirectory(dir=ROOT) as directory:
        primary = Path(directory) / "primary"
        writer = Path(directory) / "writer \u96ea"
        common = primary / ".git"
        common.mkdir(parents=True)
        writer.mkdir()
        unrelated = Path(directory) / "unrelated"
        unrelated.mkdir()
        writer_common = common
        files = (
            ".codex/config.toml", ".codex/hooks.json", ".codex/hooks/require_sol.py",
            ".codex/agents/ts6-sol.toml", ".agents/plugins/marketplace.json",
        )
        for path in files:
            for checkout in (primary, writer):
                target = checkout / path
                target.parent.mkdir(parents=True, exist_ok=True)
                data = (ROOT / path).read_bytes().replace(b"\r\n", b"\n")
                target.write_bytes(data if checkout == primary else data.replace(b"\n", b"\r\n"))

        def git_output(command, *, cwd, **_options):
            if command[1] == "worktree":
                return f"worktree {primary}\0HEAD e012\0\0worktree {writer}\0HEAD a123\0\0"
            if command[-1] == "--git-common-dir":
                return f"{writer_common if cwd == writer else common}\n"
            if command[-1] == "--show-toplevel":
                return f"{cwd}\n"
            raise AssertionError(command)

        sol, astra = "gpt-6.2-sol", "gpt-6.3-astra"
        medium = [{"reasoningEffort": "medium"}]
        high = [{"reasoningEffort": "high"}]
        sol_catalog = {sol: [*medium, *high]}
        full_catalog = {**sol_catalog, astra: [*medium, *high]}

        def run_writer(*flags, path=writer):
            with patch.object(sys, "argv", ["run_pstack.py", "--worktree", str(path), *flags]):
                run_pstack.main()

        with (
            patch.object(run_pstack, "ROOT", primary),
            patch.object(run_pstack.subprocess, "check_output", side_effect=git_output) as git,
            patch.object(run_pstack, "launch_environment", return_value=(["synthetic-runtime"], {})) as runtime,
            patch.object(run_pstack, "preflight", return_value=("trusted", sol_catalog)) as preflight,
            patch.object(run_pstack.subprocess, "call", return_value=0) as launch,
        ):
            try:
                run_writer("--high")
            except SystemExit as error:
                check(error.code == 0, f"registered writer should launch in the mocked runtime, got {error}")
            check(preflight.call_count == 2, "linked launch verifies the hook in both checkouts")
            check(preflight.call_args_list[0].kwargs["cwd"] == primary, "primary trust is checked first")
            linked_check = preflight.call_args_list[1].kwargs
            check(linked_check["cwd"] == writer and linked_check["trusted_sources"] == {
                primary / ".codex/hooks.json", writer / ".codex/hooks.json",
            }, "linked preflight recognizes only the verified project hook paths")
            check(launch.call_args.kwargs["cwd"] == writer, "linked launch uses the writer's working directory")
            command = launch.call_args.args[0]
            check("gpt-6.2-sol" in command and 'model_reasoning_effort="high"' in command, "linked writer model and effort")
            check(set((
                'sandbox_mode="workspace-write"', 'approval_policy="never"', "sandbox_workspace_write.writable_roots=[]",
                "sandbox_workspace_write.network_access=false", "sandbox_workspace_write.exclude_tmpdir_env_var=true",
                "sandbox_workspace_write.exclude_slash_tmp=true",
            )) <= set(command), "linked launcher confines writes and disables network access and approvals")
            for platform, mode, effort, options in (
                ("win32", (), "high", high),
                ("darwin", (), "medium", medium),
                ("linux", (), "medium", medium),
                ("linux", ("--high",), "high", high),
            ):
                name = f"{platform} linked writer {mode}"
                with patch.object(sys, "platform", platform):
                    launch.reset_mock()
                    preflight.reset_mock()
                    preflight.return_value = ("trusted", {sol: options})
                    try:
                        run_writer(*mode)
                    except SystemExit as error:
                        check(error.code == 0, f"{name} should launch, got {error}")
                    command = launch.call_args.args[0]
                    check(preflight.call_count == 2 and f'model_reasoning_effort="{effort}"' in command,
                          f"{name} verifies both checkouts and selects {effort}")
                    check(command[command.index("--model") + 1] == sol and f'model="{sol}"' in command,
                          f"{name} pins Sol in CLI and config")
                    launch.reset_mock()
                    preflight.reset_mock()
                    with patch("builtins.print") as message:
                        run_writer(*mode, "--check")
                    report = message.call_args.args[0]
                    check(preflight.call_count == 2 and "both checkouts" in report
                          and ("with High reasoning" in report) == (effort == "high"),
                          f"{name} check verifies both checkouts with {effort}")
                    launch.assert_not_called()

            preflight.reset_mock()
            preflight.return_value = ("trusted", {sol: medium})
            with patch.object(sys, "platform", "win32"), patch.object(sys, "argv", ["run_pstack.py"]):
                try:
                    run_pstack.main()
                except SystemExit as error:
                    check(error.code == 0, f"Windows primary launch, got {error}")
            check(preflight.call_count == 1 and launch.call_args.kwargs["cwd"] == primary
                  and 'model_reasoning_effort="medium"' in launch.call_args.args[0],
                  "Windows primary session still verifies and selects Medium")
            launch.reset_mock()
            preflight.reset_mock()

            def expect_blocked(expected, *flags, path=writer):
                try:
                    run_writer(*flags, path=path)
                except SystemExit as error:
                    matched = expected in str(error) if isinstance(expected, str) else error.code == expected
                    check(matched, f"expected {expected} for {flags}, got {error}")
                else:
                    check(False, f"launcher should be blocked by {expected} for {flags}")
                launch.assert_not_called()

            with patch.object(sys, "platform", "win32"):
                preflight.return_value = ("trusted", full_catalog)
                try:
                    run_writer("--astra-code")
                except SystemExit as error:
                    check(error.code == 0, "restricted Astra writer launch")
                cmd = launch.call_args.args[0]
                check("gpt-6.3-astra" in cmd and 'model="gpt-6.3-astra"' in cmd and 'model_reasoning_effort="high"' in cmd
                      and "agents.enabled=false" in cmd and "agents.enabled=true" not in cmd
                      and set(run_pstack.WRITER_FLAGS) <= set(cmd)
                      and launch.call_args.kwargs["cwd"] == writer, "Astra must code directly under writer restrictions")
                launch.reset_mock()
                preflight.reset_mock()
                with patch("builtins.print") as message:
                    run_writer("--astra-code", "--check")
                check(preflight.call_count == 2 and "high" in message.call_args.args[0].lower(),
                      "Astra check verifies High in both checkouts")
                launch.assert_not_called()

            with patch.object(sys, "platform", "linux"):
                for flags in (("--astra-code",), ("--astra-code", "--check")):
                    git.reset_mock()
                    runtime.reset_mock()
                    preflight.reset_mock()
                    with patch.object(sys, "stderr", StringIO()) as stderr:
                        expect_blocked(2, *flags)
                    check("--astra-code is only supported on Windows" in stderr.getvalue(), "Linux rejects Astra coding")
                    git.assert_not_called()
                    runtime.assert_not_called()
                    preflight.assert_not_called()

            for platform, mode, model, effort, wrong_effort in (
                ("win32", (), sol, "high", medium),
                ("linux", (), sol, "medium", high),
                ("win32", ("--astra-code",), astra, "high", medium),
                ("win32", ("--high",), sol, "high", medium),
                ("linux", ("--high",), sol, "high", medium),
            ):
                with patch.object(sys, "platform", platform):
                    absent = {name: efforts for name, efforts in full_catalog.items() if name != model}
                    unsupported = f"{model} does not advertise {effort}"
                    for flags in (mode, (*mode, "--check")):
                        for catalog, error in (
                            (absent, f"{model} is absent"),
                            ({**full_catalog, model: wrong_effort}, unsupported),
                            ({**full_catalog, model: None}, unsupported),
                            ({**full_catalog, model: [{"reasoningEffort": "unknown"}]}, unsupported),
                        ):
                            for prior_checks in ([], [full_catalog]):
                                preflight.reset_mock()
                                preflight.side_effect = [("trusted", entry) for entry in [*prior_checks, catalog, full_catalog]]
                                expect_blocked(error, *flags)
                                check(preflight.call_count == len(prior_checks) + 1,
                                      f"{platform} {flags} verification stops at the failed checkout")
            preflight.side_effect = None

            expect_blocked("registered linked worktree", path=unrelated)
            writer_common = unrelated / ".git"
            expect_blocked("does not resolve to the same Git checkout")
            writer_common = common
            for path in files:
                (writer / path).write_bytes(b"synthetic mismatch")
                expect_blocked(f"parity for {path}")
                (writer / path).write_bytes((primary / path).read_bytes())
            preflight.side_effect = [("untrusted", sol_catalog)]
            expect_blocked("hook is untrusted")
            preflight.side_effect = [("trusted", sol_catalog), ("source mismatch", sol_catalog)]
            expect_blocked("hook source mismatch")
            preflight.side_effect = [("trusted", sol_catalog), ("trusted", {})]
            expect_blocked("absent from the OpenAI model catalog")


def check_repository_files():
    for path in (
        "docs/delivery.md", "scripts/verified_delivery.py", "scripts/delivery_capacity.py",
        ".agents/skills/ts6-progress/SKILL.md", "AGENTS.md", "README.md", "BACKLOG.md", "docs/pstack-routing.md", "docs/engineering-setup.md",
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
    check_windows_bootstrap()
    if os.name == "posix":
        check_portable_bootstrap()
    check_launcher_preflight()
    check_preflight_timeout()
    check_linked_launcher()
    check_repository_files()
    check_tokens()
    print("Repository configuration, Sol guard, launcher and bootstrap probes, board link, and local-file exclusions verified.")
