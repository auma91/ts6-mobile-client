"""Produce or compare observations for versioned offline lab scenarios."""

import json
import re
import stat
import sys
from pathlib import Path

if __package__:
    from .replay import run_case
else:
    from replay import run_case


FIXTURES = Path(__file__).resolve().parent / "fixtures"
PROFILES = ("ts3", "ts6")
MAX_INPUT_BYTES = 256 * 1024
MAX_INTEGER = 3_600_000
LABEL = re.compile(r"[a-z][a-z_]{0,31}")
ENUM_FIELDS = {
    "connection": ("connecting", "ready", "reconnecting", "closed"),
    "room": ("none", "lobby", "voice", "locked"),
    "mic": ("closed", "open"),
    "result": ("ok", "denied", "link_lost", "uncertain", "unsupported"),
    "transfer": ("running", "aborted", "complete"),
    "share": ("off", "live"),
    "watch": ("available", "viewing", "off"),
}
INTEGER_FIELDS = {
    "epoch", "visible_rooms", "occupied_slots", "chat_attempts", "channel_receipts",
    "out_of_scope_receipts", "voice_frames", "peer_voice_markers", "partial_bytes",
    "picker_opens", "decoded_frames", "share_frames", "peer_share_markers",
}
BOOLEAN_FIELDS = {"group_preserved", "file_matches"}


class InvalidInput(Exception):
    """Input does not conform to the public observation format."""


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise InvalidInput
        result[key] = value
    return result


def parse_integer(value):
    if len(value) > 8:
        raise InvalidInput
    return int(value)


def reject_number(_value):
    raise InvalidInput


def read_json(stream):
    data = stream.read(MAX_INPUT_BYTES + 1)
    if len(data) > MAX_INPUT_BYTES:
        raise InvalidInput
    return json.loads(
        data.decode("utf-8"), object_pairs_hook=unique_object,
        parse_int=parse_integer, parse_float=reject_number, parse_constant=reject_number,
    )


def read_file(path):
    with path.open("rb") as stream:
        return read_json(stream)


def read_observations(args):
    if not args:
        return read_json(sys.stdin.buffer)
    path = Path(args[0])
    if sys.platform == "win32" and (path.drive.startswith("\\") or ":" in str(path)[len(path.drive):]):
        raise InvalidInput
    if not stat.S_ISREG(path.stat().st_mode):
        raise InvalidInput
    return read_file(path)


def has_fields(value, fields):
    return type(value) is dict and value.keys() == fields


def bounded_integer(value):
    return type(value) is int and 0 <= value <= MAX_INTEGER


def valid_field(field, value):
    if field in INTEGER_FIELDS:
        return bounded_integer(value)
    if field in BOOLEAN_FIELDS:
        return type(value) is bool
    return type(value) is str and value in ENUM_FIELDS.get(field, ())


def load_catalogue(*, check_expectations=True):
    document = read_file(FIXTURES / "scenarios.json")
    if not has_fields(document, {"schema", "cases"}) or document["schema"] != 1:
        raise InvalidInput
    cases = document["cases"]
    seen_cases = set()
    for case in cases:
        case_id = case["case"]
        if not LABEL.fullmatch(case_id) or case_id in seen_cases or not case["steps"]:
            raise InvalidInput
        seen_cases.add(case_id)
        if not case["profiles"] or any(profile not in PROFILES for profile in case["profiles"]):
            raise InvalidInput
        previous_deadline = -1
        seen_steps = set()
        for step in case["steps"]:
            step_id = step["step"]
            at_ms, deadline = step["at_ms"], step["deadline_ms"]
            if (not LABEL.fullmatch(step_id) or step_id in seen_steps
                    or not bounded_integer(at_ms) or not bounded_integer(deadline)
                    or not previous_deadline < at_ms <= deadline):
                raise InvalidInput
            if check_expectations and (
                    not step["expect"] or not all(valid_field(*item) for item in step["expect"].items())):
                raise InvalidInput
            previous_deadline = deadline
            seen_steps.add(step_id)
    return cases


def plans_for(catalogue, profile):
    return [case for case in catalogue if profile in case["profiles"]]


def sample(plans, profile):
    document = read_file(FIXTURES / "sample-observations.json")
    if not has_fields(document, {"schema", "cases"}) or document["schema"] != 1:
        raise InvalidInput
    observations = {case["case"]: case for case in document["cases"]}
    trace = {"schema": 1, "profile": profile, "cases": [observations[plan["case"]] for plan in plans]}
    validate_trace(trace, plans)
    return trace


def validate_trace(trace, plans, *, allow_legacy_recovery=False):
    if (not has_fields(trace, {"schema", "profile", "cases"})
            or type(trace["schema"]) is not int or trace["schema"] != 1):
        raise InvalidInput
    if type(trace["cases"]) is not list or len(trace["cases"]) != len(plans):
        raise InvalidInput
    for case, plan in zip(trace["cases"], plans):
        if not has_fields(case, {"case", "observations"}) or case["case"] != plan["case"]:
            raise InvalidInput
        observations, steps = case["observations"], plan["steps"]
        if type(observations) is not list or len(observations) != len(steps):
            raise InvalidInput
        previous_ms = -1
        for observation, step in zip(observations, steps):
            fields = {"step", "observed_ms", "snapshot"}
            recovery = case["case"] == "session" and step["step"] == "recovered"
            measured_recovery = recovery and not (
                allow_legacy_recovery and has_fields(observation, fields)
            )
            if measured_recovery:
                fields.update(("restored_ms", "ready_ms"))
            if not has_fields(observation, fields) or observation["step"] != step["step"]:
                raise InvalidInput
            observed_ms, snapshot = observation["observed_ms"], observation["snapshot"]
            if not bounded_integer(observed_ms) or observed_ms < previous_ms:
                raise InvalidInput
            if not has_fields(snapshot, step["expect"].keys()) or not all(
                    valid_field(*item) for item in snapshot.items()):
                raise InvalidInput
            if measured_recovery:
                restored, ready = observation["restored_ms"], observation["ready_ms"]
                if restored is not None and not (bounded_integer(restored) and step["at_ms"] <= restored <= observed_ms):
                    raise InvalidInput
                if ready is not None and not (bounded_integer(ready) and restored is not None
                                              and restored <= ready <= observed_ms):
                    raise InvalidInput
                if snapshot["connection"] == "ready" and ready is None:
                    raise InvalidInput
            previous_ms = observed_ms


def counter_increments(values):
    previous = 0
    increments = []
    for value in values:
        if value < previous:
            return None
        increments.append(value - previous)
        previous = value
    return increments


def metrics_for(plans, cases):
    steps = {case["case"]: {obs["step"]: obs for obs in case["observations"]} for case in cases}
    plan_steps = {plan["case"]: plan["steps"] for plan in plans}
    stimulus = next(step for step in plan_steps["session"] if step["step"] == "recovered")
    recovered = steps["session"]["recovered"]
    ready_ms = recovered.get("ready_ms")
    recovery_ms = None
    if ready_ms is not None and recovered["snapshot"] == stimulus["expect"]:
        recovery_ms = ready_ms - recovered["restored_ms"]

    def observed_increments(case, field):
        return counter_increments(obs["snapshot"][field] for obs in steps[case].values())

    def counter_total(case, field, after=None):
        increments = observed_increments(case, field)
        if increments is None:
            return None
        start = 0 if after is None else list(steps[case]).index(after) + 1
        return sum(increments[start:])

    chat_attempts = observed_increments("chat", "chat_attempts")
    extra_chat_attempts = None
    if chat_attempts is not None:
        chat_budget = counter_increments(step["expect"]["chat_attempts"] for step in plan_steps["chat"])
        extra_chat_attempts = sum(max(0, actual - allowed) for actual, allowed in zip(chat_attempts, chat_budget))

    metrics = {
        "recovery_ms": recovery_ms,
        "extra_chat_attempts": extra_chat_attempts,
        "voice_frames_after_close": counter_total("voice", "voice_frames", after="ptt_active"),
        "slots_after_cancel": max(steps["cancel"][step]["snapshot"]["occupied_slots"]
                                  for step in ("cancelled", "late_setup_ignored")),
        "out_of_scope_chat_receipts": counter_total("chat", "out_of_scope_receipts"),
        "classic_file_digest_match": steps["files"]["retried"]["snapshot"]["file_matches"],
    }
    if "publish" in steps:
        metrics["share_frames_after_revoke"] = counter_total("publish", "share_frames", after="publishing")
    return metrics


def compare(plans, trace):
    mismatches = []
    checkpoints = 0
    for plan, case in zip(plans, trace["cases"]):
        for step, observation in zip(plan["steps"], case["observations"]):
            checkpoints += 1
            differences = []
            if not step["at_ms"] <= observation["observed_ms"] <= step["deadline_ms"]:
                differences.append("timing")
            differences.extend(field for field, expected in step["expect"].items()
                               if observation["snapshot"][field] != expected)
            mismatches.extend({"case": plan["case"], "step": step["step"], "field": field}
                              for field in differences)
    return {
        "schema": 1,
        "profile": trace["profile"],
        "status": "mismatch" if mismatches else "pass",
        "live_interoperability": "unverified",
        "cases": len(plans),
        "checkpoints": checkpoints,
        "mismatches": mismatches,
        "metrics": metrics_for(plans, trace["cases"]),
    }


def emit(document):
    print(json.dumps(document, indent=2, sort_keys=True))


def main(args):
    try:
        if len(args) == 2 and args[0] == "sample" and args[1] in PROFILES:
            profile = args[1]
            emit(sample(plans_for(load_catalogue(), profile), profile))
            return 0
        if len(args) == 2 and args[0] == "replay" and args[1] in PROFILES:
            profile = args[1]
            plans = plans_for(load_catalogue(check_expectations=False), profile)
            emit({"schema": 1, "profile": profile, "cases": [run_case(plan, profile) for plan in plans]})
            return 0
        if args and args[0] == "compare" and len(args) <= 2:
            trace = read_observations(args[1:])
            if type(trace) is not dict or trace.get("profile") not in PROFILES:
                raise InvalidInput
            plans = plans_for(load_catalogue(), trace["profile"])
            validate_trace(trace, plans, allow_legacy_recovery=True)
            report = compare(plans, trace)
            emit(report)
            return int(report["status"] == "mismatch")
    except (InvalidInput, OSError, ValueError, RecursionError, KeyError, TypeError, AttributeError, StopIteration):
        print("Rejected interoperability input.", file=sys.stderr)
        return 2
    print("Usage: interop.py {sample|replay} {ts3|ts6} or interop.py compare [FILE]", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
