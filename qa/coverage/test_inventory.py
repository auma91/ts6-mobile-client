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
        stock = {"build": "6.99.99-beta99.1", "os": "windows", "os_build": "99.99.99999.99",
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
        return {"schema": 2, "pairs": [self.pair()], "results": list(results)}

    def validate(self, document):
        inventory.validate_evidence(document, self.plan, self.operations)

    def assert_invalid(self, document):
        with self.assertRaises(inventory.InvalidInput):
            self.validate(document)

    def cli(self, *args, payload=None):
        return subprocess.run([sys.executable, "-B", str(inventory.PLAN.with_suffix(".py")), *args],
                              input=payload, capture_output=True, check=False)

    def test_verified_opus_exchange_requires_recorded_opus_codec(self):
        doc = self.document(self.result("voice_codec"),
                            self.result("voice_codec", direction="mobile-to-mobile"))
        for codec in inventory.CODECS:
            with self.subTest(codec=codec):
                doc["pairs"][0]["servers"][0]["codec"] = codec
                if codec in ("opus-voice", "opus-music"):
                    self.validate(doc)
                else:
                    self.assert_invalid(doc)

    def test_additional_channel_codecs_have_independent_comparisons(self):
        operation = "voice_codec_additional"
        self.assertIn(operation, self.operations)
        for codec in inventory.CODECS:
            for case in inventory.CASES:
                with self.subTest(codec=codec, case=case):
                    claim = self.result(operation, case, "mobile-to-mobile")
                    doc = self.document(claim, self.result(operation, case))
                    doc["pairs"][0]["servers"][0]["codec"] = codec
                    if codec in ("none", "opus-voice", "opus-music"):
                        self.assert_invalid(doc)
                    else:
                        self.validate(doc)
                        doc["results"][1] = self.result("voice_codec", case)
                        self.assert_invalid(doc)

    def test_additional_codec_control_cannot_cover_a_different_codec(self):
        operation = "voice_codec_additional"
        self.assertIn(operation, self.operations)
        control = self.result(operation)
        claim = self.result(operation, direction="mobile-to-mobile")
        doc = self.document(control, claim)
        doc["pairs"][0]["servers"][0]["codec"] = "celt-mono"
        other_pair = self.pair()
        other_pair["id"] = 2
        other_pair["servers"][0]["codec"] = "speex-wideband"
        doc["pairs"].append(other_pair)
        claim["pair"] = 2
        self.assert_invalid(doc)
        doc["results"].append(dict(control, pair=2))
        self.validate(doc)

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
        self.validate({"schema": 2, "pairs": [], "results": []})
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

    def comparison_pair(self, cell, operation):
        # Synthetic inputs only. Keep all four possible endpoints distinct.
        pair = self.pair()
        pair["stock"]["recipient"]["device"] = 3
        pair["mobile"]["recipient"]["device"] = 4
        server = pair["servers"][0]
        server["cell"] = cell
        if cell.startswith("ts3-"):
            # Keep both storage options so only the generation rule blocks Community cases.
            server["build"] = "3.99.99"
        if operation["id"] == "voice_codec_additional":
            server["codec"] = "celt-mono"
        dependency = operation.get("requires")
        if dependency == "two_servers":
            pair["servers"].append(dict(server, configuration=2))
        elif dependency == "account":
            pair["service"] = "myteamspeak"
        elif dependency in ("community", "communities"):
            pair["service"] = "communities"
        return pair

    def test_planned_mobile_comparisons_require_matching_stock_cases(self):
        # Keep the expected lanes independent of the validator's direction table.
        mobile_lanes = {
            "local": ("mobile-local",),
            "peer": ("stock-to-mobile", "mobile-to-stock", "mobile-to-mobile"),
            "watch": ("stock-to-mobile", "mobile-to-mobile"),
            "publish": ("mobile-to-stock", "mobile-to-mobile"),
        }
        for name, operation in self.operations.items():
            path = operation["path"]
            stock = "stock-local" if path == "local" else "stock-to-stock"
            for cell in self.plan["matrix"]:
                pair = self.comparison_pair(cell, operation)
                for case, other in (("positive", "negative"), ("negative", "positive")):
                    control = self.result(name, case, stock)
                    doc = {"schema": 2, "pairs": [pair], "results": [control]}
                    if operation["generation"] not in ("both", cell.split("-")[0]):
                        with self.subTest(operation=name, cell=cell, case=case):
                            self.assert_invalid(doc)
                        continue
                    for lane in mobile_lanes[path]:
                        with self.subTest(operation=name, cell=cell, case=case, lane=lane):
                            claim = self.result(name, case, lane)
                            self.validate(dict(doc, results=[control, claim]))
                            self.assert_invalid(dict(doc, results=[claim]))
                            wrong_case = self.result(name, other, stock)
                            self.assert_invalid(dict(doc, results=[wrong_case, claim]))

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

    def test_open_mobile_gaps_and_hardware_blocks_need_no_endpoint(self):
        for operation, stock, mobile in (
            ("screen_watch", "stock-to-stock", "stock-to-mobile"),
            ("screen_publish", "stock-to-stock", "mobile-to-stock"),
            ("screen_watch", "stock-to-stock", "mobile-to-mobile"),
            ("rail_switcher", "stock-local", "mobile-local"),
        ):
            with self.subTest(direction=mobile):
                claim = self.result(operation, direction=mobile)
                doc = self.document(self.result(operation, direction=stock), claim)
                doc["pairs"][0]["mobile"] = None
                self.assert_invalid(doc)
                for status, reason in (("unimplemented", "client_gap"), ("blocked", "hardware")):
                    with self.subTest(status=status):
                        original_evidence = claim["evidence"]
                        claim.update(status=status, reason=reason)
                        self.assert_invalid(doc)
                        claim["evidence"] = None
                        self.validate(doc)
                        claim["evidence"] = original_evidence

    def test_observed_mobile_result_requires_endpoint_for_each_mobile_side(self):
        for operation, available, stock, mobile in (
            ("screen_watch", "recipient", "stock-to-stock", "stock-to-mobile"),
            ("screen_publish", "source", "stock-to-stock", "mobile-to-stock"),
            ("rail_switcher", "source", "stock-local", "mobile-local"),
        ):
            with self.subTest(direction=mobile):
                claim = self.result(operation, direction=mobile)
                doc = self.document(self.result(operation, direction=stock), claim)
                endpoints = doc["pairs"][0]["mobile"]
                missing = "source" if available == "recipient" else "recipient"
                endpoints[missing] = None
                self.validate(doc)
                endpoints[missing], endpoints[available] = endpoints[available], None
                self.assert_invalid(doc)
                claim.update(status="blocked", reason="hardware", evidence=None)
                self.validate(doc)
        doc = self.document(self.result(), self.result(direction="mobile-to-mobile"))
        doc["pairs"][0]["mobile"]["recipient"] = None
        self.assert_invalid(doc)

    def test_external_limits_and_defects_need_actual_mobile_lane_endpoints(self):
        claim = self.result(direction="stock-to-mobile")
        doc = self.document(self.result(), claim)
        claim.update(status="unsupported_external", reason={
            "dependency": "platform", "alternative": "stock_control", "retest": "os_change",
        })
        claim["evidence"].update(actor="limited", peer="unavailable")
        endpoints = doc["pairs"][0]["mobile"]
        endpoints["source"] = None
        self.validate(doc)
        doc["pairs"][0]["mobile"] = None
        self.assert_invalid(doc)
        claim.update(status="defect", reason=None)
        claim["evidence"].update(actor="mismatch", peer="matched")
        self.assert_invalid(doc)

    def test_server_os_can_be_unavailable_only_in_a_hosted_cell(self):
        doc = self.document(self.result())
        server = doc["pairs"][0]["servers"][0]
        server.update(os=None, os_build=None)
        self.validate(doc)
        server["cell"] = "ts6-self-hosted"
        self.assert_invalid(doc)

    def test_open_statuses_use_distinct_blocker_codes(self):
        record = self.result(case="negative", direction="stock-to-mobile")
        doc = self.document(record)
        for status, reason in (("untested", None), ("unimplemented", "client_gap"),
                               ("blocked", "lab_access")):
            record.update(status=status, reason=reason, evidence=None)
            self.validate(doc)
        record.update(status="unimplemented", reason="lab_access")
        self.assert_invalid(doc)
        record.update(status="blocked", reason="client_gap")
        self.assert_invalid(doc)

    def test_stock_rows_cannot_report_client_gaps(self):
        for operation, direction in (("screen_watch", "stock-to-stock"), ("rail_switcher", "stock-local")):
            with self.subTest(direction=direction):
                record = self.result(operation, direction=direction)
                record.update(status="unimplemented", reason="client_gap", evidence=None)
                self.assert_invalid(self.document(record))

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

    def test_external_limit_citing_stock_control_requires_a_passing_stock_row(self):
        for operation, stock, mobile in (
            ("screen_watch", "stock-to-stock", "stock-to-mobile"),
            ("rail_switcher", "stock-local", "mobile-local"),
        ):
            with self.subTest(direction=mobile):
                claim = self.result(operation, direction=mobile)
                claim.update(status="unsupported_external", reason={
                    "dependency": "platform", "alternative": "stock_control", "retest": "os_change",
                })
                claim["evidence"]["actor"] = "limited"
                control = self.result(operation, direction=stock)
                self.validate(self.document(claim, control))
                control.update(status="blocked", reason="lab_access", evidence=None)
                self.validate(self.document(control))
                self.assert_invalid(self.document(claim, control))
                self.assert_invalid(self.document(claim))
                self.assert_invalid(self.document(claim, self.result(operation, "negative", stock)))
                control["status"] = "unsupported_external"
                control["reason"] = dict(claim["reason"])
                self.assert_invalid(self.document(control))
                control["evidence"] = dict(claim["evidence"])
                self.assert_invalid(self.document(control))
                control["reason"]["alternative"] = "alternate_build"
                self.validate(self.document(control))
                self.assert_invalid(self.document(claim, control))

    def test_mobile_external_limit_requires_corresponding_stock_outcome_or_blocker(self):
        for alternative in ("alternate_build", "alternate_configuration", "documented_path"):
            with self.subTest(alternative=alternative):
                claim = self.result(direction="stock-to-mobile")
                claim.update(status="unsupported_external", reason={
                    "dependency": "platform", "alternative": alternative, "retest": "os_change",
                })
                claim["evidence"].update(actor="limited", peer="unavailable")
                self.assert_invalid(self.document(claim))

                control = self.result()
                self.validate(self.document(claim, control))
                control["evidence"].update(actor="limited", peer="unavailable")
                control.update(status="unsupported_external", reason=dict(claim["reason"]))
                self.validate(self.document(claim, control))
                control["reason"]["dependency"] = "network"
                self.assert_invalid(self.document(claim, control))

                control.update(status="blocked", reason="lab_access", evidence=None)
                self.validate(self.document(claim, control))
                self.assert_invalid(self.document(dict(control, reason="stock_control")))
                self.assert_invalid(self.document(claim, dict(control, case="negative")))
                self.assert_invalid(self.document(claim, dict(control, operation="screen_publish")))
                doc = self.document(claim, dict(control, pair=2))
                doc["pairs"].append(dict(self.pair(), id=2, network=2))
                self.assert_invalid(doc)
                defect = self.result()
                defect["status"] = "defect"
                defect["evidence"]["peer"] = "mismatch"
                for invalid_control in (
                    dict(control, reason="stock_control"), dict(control, reason="client_gap"),
                    dict(control, status="untested", reason=None), defect,
                ):
                    self.assert_invalid(self.document(claim, invalid_control))
                self.assert_invalid(self.document(self.result(direction="stock-to-mobile"), control))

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

    def test_multi_server_claim_requires_distinct_configuration_refs(self):
        for case in inventory.CASES:
            with self.subTest(case=case):
                multi = self.document(
                    self.result("simultaneous_servers", case),
                    self.result("simultaneous_servers", case, "mobile-to-mobile"),
                )
                servers = multi["pairs"][0]["servers"]
                servers.append(dict(servers[0], codec="opus-music"))
                self.assert_invalid(multi)
                servers[1].update(configuration=2, codec=servers[0]["codec"])
                self.validate(multi)

    def test_ringing_and_call_access_have_separate_peer_role_profiles(self):
        for operation, negative_roles in (
            ("direct_call", ["signed_in", "signed_in"]),
            ("direct_call_unavailable", ["signed_in", "unavailable_recipient"]),
            ("direct_call_signed_out", ["signed_out", "signed_in"]),
        ):
            with self.subTest(operation=operation):
                self.assertIn(operation, self.operations.keys())
                positive = self.result(operation)
                negative = self.result(operation, "negative")
                self.assertEqual(positive["evidence"]["roles"], ["signed_in", "signed_in"])
                self.assertEqual(negative["evidence"]["roles"], negative_roles)
                doc = self.document(positive, negative)
                doc["pairs"][0]["service"] = "myteamspeak"
                self.validate(doc)
                negative["evidence"]["roles"] = ["signed_out", "unavailable_recipient"]
                self.assert_invalid(doc)

    def test_account_sync_revocation_and_sign_out_are_independent(self):
        for operation, other_operation, negative_roles in (
            ("account_sync", "account_sync_sign_out", ["signed_in", "signed_in"]),
            ("account_sync_sign_out", "account_sync", ["signed_out", "signed_in"]),
        ):
            with self.subTest(operation=operation):
                self.assertIn(operation, self.operations)
                positive = self.result(operation)
                control = self.result(operation, "negative")
                claim = self.result(operation, "negative", "mobile-to-stock")
                self.assertEqual(positive["evidence"]["roles"], ["signed_in", "signed_in"])
                self.assertEqual(control["evidence"]["roles"], negative_roles)
                doc = self.document(positive, control, claim)
                pair = doc["pairs"][0]
                pair["service"] = "myteamspeak"
                self.assert_invalid(doc)
                pair["stock"]["recipient"]["device"] = 3
                self.validate(doc)
                pair["mobile"]["source"]["device"] = 3
                self.assert_invalid(doc)
                pair["mobile"]["source"]["device"] = 2
                doc["results"][1] = self.result(other_operation, "negative")
                self.assert_invalid(doc)
                doc["results"][1] = control
                claim["evidence"]["roles"] = [negative_roles[0], "unavailable_recipient"]
                self.assert_invalid(doc)

    def test_address_like_metadata_is_rejected_without_echo_for_every_endpoint(self):
        for kind in ("stock", "mobile"):
            for role in ("source", "recipient"):
                for field in ("build", "os", "os_build"):
                    with self.subTest(kind=kind, role=role, field=field):
                        doc = self.document(self.result())
                        pair = self.pair()
                        pair.update(id=2, network=2)
                        doc["pairs"].append(pair)
                        pair[kind][role][field] = "192.0.2.17"
                        result = self.cli("check-evidence", payload=json.dumps(doc).encode())
                        self.assertEqual(result.returncode, 2)
                        self.assertEqual(result.stdout, b"")
                        self.assertEqual(result.stderr.strip(), b"Invalid coverage inventory or evidence.")

    def test_version_metadata_rejects_addresses_and_preserves_structured_builds(self):
        for field, values in (
            ("build", ("192.0.2.17-beta1", "1.192.0.2.17", "192.000.002.017", "192.0.2.17:9987")),
            ("os", ("host.invalid", "192.0.2.17", "2001:db8::17")),
            ("os_build", ("192.0.2.17+23A17", "host.invalid", "2001:db8::17")),
        ):
            for value in values:
                with self.subTest(field=field, value=value):
                    doc = self.document(self.result())
                    doc["pairs"][0]["stock"]["source"][field] = value
                    self.assert_invalid(doc)
        doc = self.document(self.result())
        servers = doc["pairs"][0]["servers"]
        servers.append(dict(servers[0], configuration=2))
        for server in servers:
            for field, value in (("build", "6.0.2.17"), ("os_build", "192.0.2.17")):
                with self.subTest(field=field):
                    original = server[field]
                    server[field] = value
                    self.assert_invalid(doc)
                    server[field] = original
        pair = doc["pairs"][0]
        pair["stock"]["source"].update(build="6.0.0-beta5.3", os_build="10.0.22631.3155")
        pair["mobile"]["recipient"].update(os="ios", os_build="18.1+22B83")
        self.validate(doc)

    def test_redacted_refs_require_controlled_formats(self):
        for path in (
            ("pairs", 0, "id"), ("pairs", 0, "network"),
            ("pairs", 0, "servers", 0, "configuration"),
            ("pairs", 0, "stock", "source", "device"), ("pairs", 0, "mobile", "recipient", "device"),
            ("results", 0, "pair"), ("results", 0, "evidence", "run"), ("results", 0, "evidence", "artifact"),
        ):
            for value in ("192.0.2.17", "1", True, 0, 1_000_000_000):
                with self.subTest(path=path, value=value):
                    doc = self.document(self.result())
                    record = doc
                    for field in path[:-1]:
                        record = record[field]
                    record[path[-1]] = value
                    self.assert_invalid(doc)

    def test_cli_rejects_untrusted_values_and_arguments_without_echo(self):
        marker = "PRIVATE-CANARY-231"
        doc = self.document(self.result())
        doc["results"][0]["evidence"]["notes"] = marker
        results = [self.cli(marker)]
        for payload in (
            json.dumps(doc).encode(),
            b'{"schema": 2, "schema": 2, "pairs": [], "results": []}',
            b'{"schema": 1, "pairs": [], "results": []}',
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
