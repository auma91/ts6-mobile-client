import copy
import json
import subprocess
import sys
import unittest

import inventory


class CoverageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with inventory.PLAN.open("rb") as stream:
            cls.plan = inventory.read_json(stream)
        cls.operations = inventory.validate_plan(cls.plan)

    def pair(self):
        # Version-shaped placeholders exercise the schema. These are never lab observations.
        stock = {"build": "6.99.99-beta99.1", "os": "windows", "os_build": "99.99.99.99",
                 "abi": "x86_64", "device": 1}
        mobile = {"build": "99.99.99+9", "revision": "a" * 40, "os": "android",
                  "os_build": "99.99.99+ZZ9Z.999999.999", "abi": "arm64", "device": 2}
        return {
            "id": 1,
            "servers": [{"cell": "ts6-hosted", "build": "6.99.99-beta99", "storage": "both",
                         "os": "linux", "os_build": "99.99.99", "codec": "opus-voice", "configuration": 1}],
            "network": 1, "service": "none",
            "stock": {"source": stock, "recipient": dict(stock)},
            "mobile": {"source": mobile, "recipient": dict(mobile)},
        }

    def result(self, operation="screen_watch", case="positive", direction="stock-to-stock"):
        entry = self.operations[operation]
        roles = self.plan["roles"][entry["roles"]][case]
        evidence = {"run": 1, "artifact": 1, "roles": list(roles), "actor": "matched"}
        if entry["path"] != "local":
            evidence["peer"] = "matched"
        return {"pair": 1, "operation": operation, "case": case, "direction": direction,
                "status": "verified_equivalent", "reason": None, "evidence": evidence}

    def document(self, *results):
        return {"schema": 1, "pairs": [self.pair()], "results": list(results)}

    def validate(self, document):
        inventory.validate_evidence(document, self.plan, self.operations)

    def assert_invalid(self, document):
        with self.assertRaises(inventory.InvalidInput):
            self.validate(document)

    def cli(self, *args, payload=None):
        return subprocess.run([sys.executable, "-B", str(inventory.PLAN.with_suffix(".py")), *args],
                              input=payload, capture_output=True, check=False)

    def test_checked_in_plan_leaves_all_live_cells_open(self):
        self.assertEqual(self.plan["matrix"], {
            "ts3-hosted": "untested", "ts3-self-hosted": "untested",
            "ts6-hosted": "untested", "ts6-self-hosted": "untested",
        })
        required = {"account_dm", "account_offline_delivery", "account_sync", "camera_watch", "camera_publish", "record_voice",
                    "record_multitrack", "simultaneous_streams", "classic_upload", "classic_download",
                    "camera_and_screen", "community_storage", "community_upload", "community_download",
                    "community_resume", "legacy_media_control", "reactions",
                    "return_to_busy_room", "stay_in_control", "share_during_voice"}
        self.assertLessEqual(required, self.operations.keys())
        self.validate({"schema": 1, "pairs": [], "results": []})
        result = self.cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"4 open live matrix cells", result.stdout)

    def test_plan_requires_cases_known_roles_and_unique_operations(self):
        for mutation in (
            lambda plan: plan["matrix"].pop("ts3-hosted"),
            lambda plan: plan["families"]["access_presence"][0].pop("negative"),
            lambda plan: plan["families"]["access_presence"][0].update(roles="missing_role"),
            lambda plan: plan["families"]["access_presence"].append(
                plan["families"]["access_presence"][0]),
        ):
            plan = copy.deepcopy(self.plan)
            mutation(plan)
            with self.assertRaises(inventory.InvalidInput):
                inventory.validate_plan(plan)

    def test_mobile_claim_requires_same_operation_case_and_pair_control(self):
        control = self.result()
        claim = self.result(direction="stock-to-mobile")
        self.validate(self.document(claim, control))
        for other_control in (None, self.result(case="negative"), self.result(operation="screen_publish")):
            with self.subTest(control=other_control):
                doc = self.document(claim, other_control) if other_control else self.document(claim)
                self.assert_invalid(doc)
        doc = self.document(claim, control)
        other_pair = self.pair()
        other_pair["id"] = 2
        other_pair["stock"]["source"]["build"] = "6.99.98-beta99.1"
        doc["pairs"].append(other_pair)
        claim["pair"] = 2
        self.assert_invalid(doc)

    def test_watch_publish_and_legacy_control_have_separate_directions(self):
        self.assert_invalid(self.document(self.result(direction="mobile-to-stock")))
        self.assert_invalid(self.document(self.result("screen_publish", direction="stock-to-mobile")))
        self.validate(self.document(self.result("screen_publish"),
                                    self.result("screen_publish", direction="mobile-to-stock")))
        legacy = self.document(self.result("legacy_media_control", "negative"))
        self.assert_invalid(legacy)
        legacy["pairs"][0]["servers"][0].update(cell="ts3-self-hosted", build="3.99.99", storage="classic")
        self.validate(legacy)

    def test_compatibility_claim_requires_exact_builds_os_roles_and_peer_observation(self):
        for mutation in (
            lambda doc: doc["pairs"][0]["servers"][0].update(build="latest"),
            lambda doc: doc["pairs"][0]["stock"]["recipient"].pop("os_build"),
            lambda doc: doc["pairs"][0]["mobile"]["source"].update(revision="main"),
            lambda doc: doc["results"][0]["evidence"].update(roles=["moderator", "member"]),
            lambda doc: doc["results"][0]["evidence"].update(artifact=True),
            lambda doc: doc["results"][0]["evidence"].update(peer="unavailable"),
            lambda doc: doc["results"][0]["evidence"].pop("peer"),
            lambda doc: doc["results"][0].update(evidence=None),
            lambda doc: doc["results"][0].update(status="verified_mobile_adaptation"),
            lambda doc: doc["results"].append(doc["results"][0]),
        ):
            doc = self.document(self.result())
            mutation(doc)
            self.assert_invalid(doc)

    def test_local_adaptation_uses_a_local_stock_reference(self):
        ref = self.result("rail_switcher", direction="stock-local")
        claim = self.result("rail_switcher", direction="mobile-local")
        claim["status"] = "verified_mobile_adaptation"
        self.validate(self.document(ref, claim))
        claim["evidence"]["peer"] = "matched"
        self.assert_invalid(self.document(ref, claim))

    def test_stock_only_control_can_be_recorded_before_mobile_builds_exist(self):
        doc = self.document(self.result())
        doc["pairs"][0]["mobile"] = None
        self.validate(doc)
        doc["results"].append(self.result(direction="stock-to-mobile"))
        self.assert_invalid(doc)

    def test_server_os_can_be_unavailable_only_in_a_hosted_cell(self):
        doc = self.document(self.result())
        server = doc["pairs"][0]["servers"][0]
        server.update(os=None, os_build=None)
        self.validate(doc)
        server["cell"] = "ts6-self-hosted"
        self.assert_invalid(doc)

    def test_open_statuses_use_distinct_blocker_codes(self):
        record = self.result(case="negative")
        doc = self.document(record)
        for status, reason in (("untested", None), ("unimplemented", "client_gap"),
                               ("blocked", "lab_access")):
            record.update(status=status, reason=reason, evidence=None)
            self.validate(doc)
        record.update(status="unimplemented", reason="lab_access")
        self.assert_invalid(doc)
        record.update(status="blocked", reason="client_gap")
        self.assert_invalid(doc)

    def test_external_limit_requires_an_observation_alternative_and_retest_trigger(self):
        record = self.result(case="negative")
        record.update(status="unsupported_external", reason={
            "dependency": "codec", "alternative": "alternate_build", "retest": "codec_change",
        })
        doc = self.document(record)
        self.assert_invalid(doc)
        record["evidence"].update(actor="limited", peer="unavailable")
        self.validate(doc)
        record["reason"]["dependency"] = "client_gap"
        self.assert_invalid(doc)
        record["reason"]["dependency"] = "codec"
        record["reason"].pop("retest")
        self.assert_invalid(doc)

    def test_defect_needs_a_mismatch_and_cannot_pass_as_a_control(self):
        control = self.result()
        control["status"] = "defect"
        self.assert_invalid(self.document(control))
        control["evidence"]["peer"] = "mismatch"
        self.validate(self.document(control))
        self.assert_invalid(self.document(control, self.result(direction="stock-to-mobile")))

    def test_verified_service_storage_and_multi_server_claims_need_matching_context(self):
        account = self.document(self.result("account_dm"))
        self.assert_invalid(account)
        account["pairs"][0]["service"] = "myteamspeak"
        self.validate(account)
        community = self.document(self.result("community_storage"))
        community["pairs"][0]["service"] = "communities"
        community["pairs"][0]["servers"][0]["storage"] = "classic"
        self.assert_invalid(community)
        community["pairs"][0]["servers"][0]["storage"] = "community"
        self.validate(community)
        community["results"] = [self.result("classic_download")]
        self.assert_invalid(community)
        multi = self.document(self.result("simultaneous_servers"))
        self.assert_invalid(multi)
        initial = multi["pairs"][0]["servers"][0]
        multi["pairs"][0]["servers"].append(dict(initial, configuration=2))
        self.validate(multi)

    def test_cli_rejects_untrusted_values_and_arguments_without_echo(self):
        marker = "PRIVATE-CANARY-231"
        doc = self.document(self.result())
        doc["results"][0]["evidence"]["notes"] = marker
        results = [self.cli(marker)]
        for payload in (
            json.dumps(doc).encode(),
            b'{"schema": 1, "schema": 1, "pairs": [], "results": []}',
            b'{"schema": NaN, "pairs": [], "results": []}',
            b"[" * 1200 + marker.encode() + b"]" * 1200,
            b" " * inventory.MAX_INPUT_BYTES + marker.encode(),
            b"\xff" + marker.encode(),
        ):
            results.append(self.cli("check-evidence", payload=payload))
        for result in results:
            self.assertEqual(result.returncode, 2)
            self.assertEqual(result.stdout, b"")
            self.assertNotIn(marker.encode(), result.stderr)
            self.assertEqual(result.stderr.strip(), b"Invalid coverage inventory or evidence.")


if __name__ == "__main__":
    unittest.main()
