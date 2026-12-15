"""Require explicit Sol routing for Codex agent dispatches."""

import json
from pathlib import Path
import sys
import tomllib


def deny(reason):
    return {
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    }


def main():
    try:
        config = Path(__file__).resolve().parents[1] / "config.toml"
        with config.open("rb") as stream:
            model = tomllib.load(stream)["agents"]["default_subagent_model"]
        request = json.load(sys.stdin)["tool_input"]
        if not isinstance(request, dict):
            raise ValueError("expected spawn arguments")
    except (OSError, KeyError, TypeError, ValueError):
        print(json.dumps(deny("Cannot verify the TS6 Sol dispatch policy. Stop and check the hook input and project config.")))
        return

    if model not in ("gpt-6.2-sol", "gpt-6.3-sol") or request.get("model") != model:
        result = deny(f"TS6 workers require an explicit {model} model. Inheritance and fallback are blocked.")
    elif request.get("agent_type") != "ts6-sol":
        result = deny("TS6 workers require the repo-pinned ts6-sol agent type.")
    elif request.get("reasoning_effort") not in ("medium", "high"):
        result = deny("TS6 workers require explicit medium or high reasoning effort.")
    elif request.get("model_provider", "openai") != "openai":
        result = deny("TS6 workers require the OpenAI provider.")
    elif request.get("fork_context") is True or request.get("fork_turns") != "none":
        result = deny("Start TS6 workers from a scoped brief so the pinned agent role applies.")
    else:
        result = {}
    print(json.dumps(result))


if __name__ == "__main__":
    main()
