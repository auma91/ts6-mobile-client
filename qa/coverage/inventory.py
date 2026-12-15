"""Validate the offline stock-peer plan and its reduced evidence format."""

import json
import re
import sys
from pathlib import Path


PLAN = Path(__file__).with_name("inventory.json")
EVIDENCE_SCHEMA = 2
MAX_INPUT_BYTES = 256 * 1024
MATRIX = ("ts3-hosted", "ts3-self-hosted", "ts6-hosted", "ts6-self-hosted")
CASES = ("positive", "negative")
DIRECTIONS = {
    "peer": ("stock-to-stock", "stock-to-mobile", "mobile-to-stock", "mobile-to-mobile"),
    "watch": ("stock-to-stock", "stock-to-mobile", "mobile-to-mobile"),
    "publish": ("stock-to-stock", "mobile-to-stock", "mobile-to-mobile"),
    "local": ("stock-local", "mobile-local"),
}
ROLES = (
    "newcomer", "returning_member", "member", "restricted_member", "requester",
    "moderator", "administrator", "signed_in", "signed_out", "offline_contact", "unavailable_recipient",
)
VERIFIED = ("verified_equivalent", "verified_mobile_adaptation")
BLOCKERS = ("lab_access", "authorization", "hardware", "service_access", "dependency", "stock_control")
LIMITS = ("service", "rights", "server", "codec", "network", "platform")
ALTERNATIVES = ("stock_control", "alternate_build", "alternate_configuration", "documented_path")
RETEST = ("service_change", "rights_change", "build_change", "configuration_change",
          "codec_change", "network_change", "os_change")
PEER_OBSERVATIONS = ("matched", "mismatch", "limited", "unavailable")
DESKTOP_OS = ("windows", "macos", "linux")
MOBILE_OS = ("android", "ios", "ipados")
SERVER_OS = (*DESKTOP_OS, "freebsd")
ABI = ("x86", "x86_64", "armv7", "arm64")
OPUS_CODECS = ("opus-voice", "opus-music")
ADDITIONAL_CODECS = ("speex-narrowband", "speex-wideband", "speex-ultrawideband", "celt-mono")
CODECS = ("none", *OPUS_CODECS, *ADDITIONAL_CODECS)
LABEL = re.compile(r"[a-z][a-z0-9_]{0,47}")
VERSION = re.compile(r"[0-9]{1,8}(?:\.[0-9]{1,8}){2,4}"
                     r"(?:-(?:alpha|beta|rc)[.-]?[0-9]{1,5}(?:\.[0-9]{1,5}){0,2})?"
                     r"(?:\+[0-9]{1,10})?")
OS_BUILD = re.compile(r"[0-9]{1,8}(?:\.[0-9]{1,8}){1,4}"
                      r"(?:\+(?:[0-9]{2}[A-Z][0-9]{1,6}[a-z]?|"
                      r"[A-Z]{2}[0-9][A-Z]\.[0-9]{6}\.[0-9]{3}(?:\.[A-Z0-9]{1,4})?))?")
REVISION = re.compile(r"[0-9a-f]{40}")


class InvalidInput(Exception):
    """A document does not conform to the coverage format."""


def require(condition):
    if not condition:
        raise InvalidInput


def unique_object(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs))
    return result


def parse_integer(value):
    require(len(value) <= 9)
    return int(value)


def reject_number(_value):
    raise InvalidInput


def read_json(stream):
    data = stream.read(MAX_INPUT_BYTES + 1)
    require(len(data) <= MAX_INPUT_BYTES)
    return json.loads(
        data.decode("utf-8"), object_pairs_hook=unique_object, parse_int=parse_integer,
        parse_float=reject_number, parse_constant=reject_number,
    )


def fields(value, keys):
    require(type(value) is dict and value.keys() == keys)


def matches(value, pattern):
    return type(value) is str and pattern.fullmatch(value) is not None


def matches_version(value, pattern):
    if not matches(value, pattern):
        return False
    release = re.split(r"[-+]", value, maxsplit=1)[0]
    parts = [int(part) for part in release.split(".")]
    # Qualifiers and extra components can leave an IPv4 address in the numeric release.
    return not any(all(part <= 255 for part in parts[start:start + 4])
                   for start in range(len(parts) - 3))


def identifier(value):
    return type(value) is int and 1 <= value <= 999_999_999


def validate_plan(plan):
    fields(plan, {"schema", "matrix", "roles", "families"})
    require(type(plan["schema"]) is int and plan["schema"] == 1)
    fields(plan["matrix"], set(MATRIX))
    require(all(status == "untested" for status in plan["matrix"].values()))
    require(type(plan["roles"]) is dict and plan["roles"])
    for name, profile in plan["roles"].items():
        require(matches(name, LABEL))
        fields(profile, set(CASES))
        for roles in profile.values():
            require(type(roles) is list and 1 <= len(roles) <= 2)
            require(all(role in ROLES for role in roles))

    operations = {}
    require(type(plan["families"]) is dict and plan["families"])
    for family, entries in plan["families"].items():
        require(matches(family, LABEL) and type(entries) is list and entries)
        for operation in entries:
            keys = {"id", "generation", "path", "roles", *CASES}
            require(type(operation) is dict and operation.keys() - keys <= {"requires"})
            require(keys <= operation.keys())
            require(operation.get("requires") in (
                None, "classic", "community", "communities", "account", "two_servers",
            ))
            name, path, roles = operation["id"], operation["path"], operation["roles"]
            require(matches(name, LABEL) and name not in operations)
            require(operation["generation"] in ("both", "ts3", "ts6"))
            require(type(path) is str and path in DIRECTIONS)
            require(type(roles) is str and roles in plan["roles"])
            require(all(len(actors) == (1 if path == "local" else 2)
                        for actors in plan["roles"][roles].values()))
            for case in CASES:
                outcome = operation[case]
                require(type(outcome) is str and 0 < len(outcome.strip()) <= 400)
            operations[name] = operation
    return operations


def validate_server(server):
    fields(server, {"cell", "build", "os", "os_build", "configuration", "codec", "storage"})
    require(server["cell"] in MATRIX and matches_version(server["build"], VERSION))
    generation, deployment = server["cell"].split("-", 1)
    require(server["build"].startswith(generation[2:] + "."))
    if server["os"] is None:
        require(deployment == "hosted" and server["os_build"] is None)
    else:
        require(server["os"] in SERVER_OS and matches_version(server["os_build"], OS_BUILD))
    require(identifier(server["configuration"]) and server["codec"] in CODECS)
    require(server["storage"] in ("none", "classic", "community", "both"))


def validate_endpoint(endpoint, mobile):
    keys = {"build", "os", "os_build", "abi", "device"}
    fields(endpoint, keys | {"revision"} if mobile else keys)
    require(matches_version(endpoint["build"], VERSION) and matches_version(endpoint["os_build"], OS_BUILD))
    require(endpoint["os"] in (MOBILE_OS if mobile else DESKTOP_OS))
    require(endpoint["abi"] in ABI and identifier(endpoint["device"]))
    if mobile:
        require(matches(endpoint["revision"], REVISION))


def validate_pair(pair):
    fields(pair, {"id", "servers", "network", "service", "stock", "mobile"})
    require(identifier(pair["id"]) and identifier(pair["network"]))
    require(pair["service"] in ("none", "myteamspeak", "communities"))
    require(type(pair["servers"]) is list and 1 <= len(pair["servers"]) <= 2)
    for server in pair["servers"]:
        validate_server(server)
    for kind in ("stock", "mobile"):
        endpoints = pair[kind]
        if kind == "mobile" and endpoints is None:
            continue
        fields(endpoints, {"source", "recipient"})
        require(any(endpoint is not None for endpoint in endpoints.values()))
        for endpoint in endpoints.values():
            if kind == "mobile" and endpoint is None:
                continue
            validate_endpoint(endpoint, mobile=kind == "mobile")


def lane_endpoints(pair, direction):
    source_kind, _, recipient_kind = direction.partition("-to-")
    source = (pair[source_kind.removesuffix("-local")] or {}).get("source")
    if not recipient_kind:
        return (source,)
    recipient = (pair[recipient_kind] or {}).get("recipient")
    return source, recipient


def validate_observation(status, evidence, reason, roles, local):
    if status in ("untested", "unimplemented", "blocked"):
        require(evidence is None)
        allowed = {"untested": (None,), "unimplemented": ("client_gap",), "blocked": BLOCKERS}
        require(reason in allowed[status])
        return

    keys = {"run", "artifact", "roles", "actor"}
    fields(evidence, keys if local else keys | {"peer"})
    require(identifier(evidence["run"]) and identifier(evidence["artifact"]))
    require(evidence["roles"] == roles)
    actor, peer = evidence["actor"], evidence.get("peer")
    require(local or peer in PEER_OBSERVATIONS)
    if status in VERIFIED:
        require(reason is None and actor == "matched" and (local or peer == "matched"))
    elif status == "defect":
        require(reason is None and actor in ("matched", "mismatch") and "mismatch" in (actor, peer))
    else:
        require(status == "unsupported_external" and actor == "limited" and peer != "mismatch")
        fields(reason, {"dependency", "alternative", "retest"})
        require(reason["dependency"] in LIMITS and reason["alternative"] in ALTERNATIVES
                and reason["retest"] in RETEST)


def validate_verified_context(pair, operation, case, endpoints):
    if operation["id"] == "voice_codec" and case == "positive":
        require(pair["servers"][0]["codec"] in OPUS_CODECS)
    if operation["id"] in ("account_sync", "account_sync_sign_out"):
        source, recipient = endpoints
        require(source["device"] != recipient["device"])
    dependency = operation.get("requires")
    storage = pair["servers"][0]["storage"]
    if dependency == "classic":
        require(storage in ("classic", "both"))
    elif dependency == "community":
        require(storage in ("community", "both") and pair["service"] == "communities")
    elif dependency == "communities":
        require(pair["service"] == "communities")
    elif dependency == "account":
        require(pair["service"] == "myteamspeak")
    elif dependency == "two_servers":
        servers = pair["servers"]
        require(len(servers) == 2 and servers[0]["configuration"] != servers[1]["configuration"])


def validate_evidence(document, plan, operations):
    fields(document, {"schema", "pairs", "results"})
    require(type(document["schema"]) is int and document["schema"] == EVIDENCE_SCHEMA)
    require(type(document["pairs"]) is list and type(document["results"]) is list)
    pairs, signatures = {}, set()
    for pair in document["pairs"]:
        validate_pair(pair)
        signature = json.dumps({key: value for key, value in pair.items() if key != "id"}, sort_keys=True)
        require(pair["id"] not in pairs and signature not in signatures)
        pairs[pair["id"]] = pair
        signatures.add(signature)

    results = {}
    for result in document["results"]:
        fields(result, {"pair", "operation", "case", "direction", "status", "evidence", "reason"})
        pair_id, name, case, direction = (result[key] for key in ("pair", "operation", "case", "direction"))
        require(identifier(pair_id) and pair_id in pairs and matches(name, LABEL) and name in operations)
        pair, operation = pairs[pair_id], operations[name]
        generation = pair["servers"][0]["cell"].split("-", 1)[0]
        require(operation["generation"] in ("both", generation))
        directions = DIRECTIONS[operation["path"]]
        require(case in CASES and direction in directions)
        stock_control = direction == directions[0]
        key = (pair_id, name, case, direction)
        require(key not in results)
        status, evidence, reason = (result[field] for field in ("status", "evidence", "reason"))
        require(not stock_control or status not in ("unimplemented", "verified_mobile_adaptation"))
        roles = plan["roles"][operation["roles"]][case]
        validate_observation(status, evidence, reason, roles, operation["path"] == "local")
        if stock_control and status == "blocked":
            require(reason != "stock_control")
        if stock_control and status == "unsupported_external":
            require(reason["alternative"] != "stock_control")
        endpoints = lane_endpoints(pair, direction)
        open_without_endpoint = status == "unimplemented" or (status == "blocked" and reason == "hardware")
        if not open_without_endpoint:
            require(all(endpoint is not None for endpoint in endpoints))
        if evidence is not None and name == "voice_codec_additional":
            require(pair["servers"][0]["codec"] in ADDITIONAL_CODECS)
        if status in VERIFIED:
            validate_verified_context(pair, operation, case, endpoints)
        results[key] = result

    for (pair_id, name, case, direction), result in results.items():
        stock_direction = DIRECTIONS[operations[name]["path"]][0]
        status = result["status"]
        if direction == stock_direction or status not in (*VERIFIED, "unsupported_external"):
            continue
        control = results.get((pair_id, name, case, stock_direction))
        require(control is not None)
        if control["status"] == "verified_equivalent":
            continue
        reason = result["reason"]
        require(status == "unsupported_external" and reason["alternative"] != "stock_control")
        require(control["status"] == "blocked" or (
            control["status"] == "unsupported_external"
            and control["reason"]["dependency"] == reason["dependency"]
        ))


def main(args):
    try:
        require(args in ([], ["check-evidence"]))
        with PLAN.open("rb") as stream:
            plan = read_json(stream)
        operations = validate_plan(plan)
        if args:
            document = read_json(sys.stdin.buffer)
            validate_evidence(document, plan, operations)
            print("Coverage evidence format valid.")
        else:
            print(f"Coverage plan valid: {len(operations)} operations, {len(MATRIX)} open live matrix cells.")
    except (InvalidInput, OSError, ValueError, RecursionError):
        print("Invalid coverage inventory or evidence.", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
