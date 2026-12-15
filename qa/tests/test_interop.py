import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


RUNNER = Path(__file__).resolve().parents[1] / "interop.py"
CANARY = "PRIVATE-INTEROP-CANARY-4F302"


def recovery_observation(trace):
    return next(obs for obs in trace["cases"][0]["observations"] if obs["step"] == "recovered")


class InteropTests(unittest.TestCase):
    def cli(self, *args, input=None):
        return subprocess.run(
            [sys.executable, "-B", str(RUNNER), *args],
            input=input, capture_output=True, timeout=10, check=False,
        )

    def sample(self, profile="ts3"):
        result = self.cli("sample", profile)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(result.stderr, b"")
        return json.loads(result.stdout)

    def compare(self, trace):
        return self.cli("compare", input=json.dumps(trace).encode())

    def assert_rejected(self, result):
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, b"")
        self.assertNotIn(CANARY.encode(), result.stderr)
        self.assertIn(result.stderr.strip(), (
            b"Rejected interoperability input.",
            b"Usage: interop.py {sample|replay} {ts3|ts6} or interop.py compare [FILE]",
        ))

    def test_both_sample_profiles_compare_deterministically(self):
        for profile in ("ts3", "ts6"):
            with self.subTest(profile=profile):
                sample = self.sample(profile)
                self.assertEqual(sample, self.sample(profile))
                result = self.compare(sample)
                self.assertEqual(result.returncode, 0, result.stderr.decode())
                self.assertEqual(result.stderr, b"")
                self.assertEqual(result.stdout, self.compare(sample).stdout)
                report = json.loads(result.stdout)
                self.assertEqual(report["status"], "pass")
                self.assertEqual(report["live_interoperability"], "unverified")
                self.assertEqual(report["checkpoints"], 21 if profile == "ts3" else 27)
                self.assertEqual(report["metrics"]["recovery_ms"], 37)
                self.assertEqual(report["metrics"]["extra_chat_attempts"], 0)
                self.assertEqual(report["metrics"]["voice_frames_after_close"], 0)

    def test_legacy_recovery_without_timestamps_compares_for_both_profiles(self):
        for profile in ("ts3", "ts6"):
            with self.subTest(profile=profile):
                trace = self.sample(profile)
                measured = self.compare(trace)
                self.assertEqual(measured.returncode, 0, measured.stderr.decode())
                expected = json.loads(measured.stdout)
                recovery = recovery_observation(trace)
                self.assertEqual(recovery.pop("restored_ms"), 500)
                self.assertEqual(recovery.pop("ready_ms"), 537)
                expected["metrics"]["recovery_ms"] = None

                result = self.compare(trace)
                self.assertEqual(result.returncode, 0, result.stderr.decode())
                self.assertEqual(result.stderr, b"")
                self.assertEqual(json.loads(result.stdout), expected)

    def test_recovery_snapshot_mismatch_leaves_duration_unknown(self):
        for profile in ("ts3", "ts6"):
            for legacy in (False, True):
                with self.subTest(profile=profile, legacy=legacy):
                    trace = self.sample(profile)
                    recovery = recovery_observation(trace)
                    if legacy:
                        del recovery["restored_ms"], recovery["ready_ms"]
                    recovery["snapshot"]["group_preserved"] = False
                    recovery["observed_ms"] = 601

                    result = self.compare(trace)
                    self.assertEqual(result.returncode, 1, result.stderr.decode())
                    self.assertEqual(result.stderr, b"")
                    report = json.loads(result.stdout)
                    self.assertEqual(report["status"], "mismatch")
                    self.assertEqual(report["mismatches"], [
                        {"case": "session", "step": "recovered", "field": "timing"},
                        {"case": "session", "step": "recovered", "field": "group_preserved"},
                    ])
                    self.assertIsNone(report["metrics"]["recovery_ms"])

    def test_recovery_accepts_only_exact_observation_shapes(self):
        for profile in ("ts3", "ts6"):
            trace = self.sample(profile)
            recovery = recovery_observation(trace)
            measured = recovery.copy()
            legacy = {field: recovery[field] for field in ("step", "observed_ms", "snapshot")}
            invalid_observations = (
                ("missing restored_ms", {**legacy, "ready_ms": measured["ready_ms"]}),
                ("missing ready_ms", {**legacy, "restored_ms": measured["restored_ms"]}),
                ("missing observed_ms", {"step": "recovered", "snapshot": legacy["snapshot"]}),
                ("ill-typed legacy observed_ms", {**legacy, "observed_ms": CANARY}),
                ("out-of-order legacy observed_ms", {**legacy, "observed_ms": 0}),
                ("extra legacy key", {**legacy, CANARY: CANARY}),
                ("extra measured key", {**measured, CANARY: CANARY}),
            )
            for reason, invalid in invalid_observations:
                with self.subTest(profile=profile, reason=reason):
                    recovery.clear()
                    recovery.update(invalid)
                    self.assert_rejected(self.compare(trace))

            recovery.clear()
            recovery.update(measured)
            for field in ("restored_ms", "ready_ms"):
                with self.subTest(profile=profile, duplicate=field):
                    key = json.dumps(field) + ":"
                    duplicate = key + json.dumps(CANARY) + ", " + key
                    payload = json.dumps(trace).replace(key, duplicate, 1).encode()
                    self.assert_rejected(self.cli("compare", input=payload))

    def test_valid_but_wrong_snapshot_reports_regression(self):
        sample = self.sample()
        observations = sample["cases"][0]["observations"]
        observations[1]["snapshot"]["room"] = "locked"
        result = self.compare(sample)
        self.assertEqual(result.returncode, 1, result.stderr.decode())
        report = json.loads(result.stdout)
        self.assertEqual(report["status"], "mismatch")
        self.assertEqual(report["mismatches"], [
            {"case": "session", "step": "denied_move", "field": "room"},
        ])
        self.assertEqual(result.stderr, b"")

    def test_recovery_timestamps_must_belong_to_the_observed_interval(self):
        invalid_pairs = (
            (499, 537), (520, 519), (500, 538), (None, 537), (500, None), (500, True),
            (True, 537), (CANARY, 537), (500, CANARY), (500, 537.0), (None, None),
        )
        for profile in ("ts3", "ts6"):
            trace = self.sample(profile)
            recovery = recovery_observation(trace)
            for restored, ready in invalid_pairs:
                with self.subTest(profile=profile, restored=restored, ready=ready):
                    recovery.update(restored_ms=restored, ready_ms=ready)
                    self.assert_rejected(self.compare(trace))

    def test_late_recovery_and_post_close_voice_are_counted(self):
        sample = self.sample()
        recovery = recovery_observation(sample)
        recovery["observed_ms"] += 200
        recovery["ready_ms"] += 200
        voice = next(case for case in sample["cases"] if case["case"] == "voice")
        voice["observations"][-1]["snapshot"]["voice_frames"] += 2
        result = self.compare(sample)
        self.assertEqual(result.returncode, 1, result.stderr.decode())
        report = json.loads(result.stdout)
        self.assertEqual(report["metrics"]["recovery_ms"], 237)
        self.assertEqual(report["metrics"]["voice_frames_after_close"], 2)
        self.assertIn({"case": "session", "step": "recovered", "field": "timing"},
                      report["mismatches"])

    def test_ts6_watch_and_publish_compare_separately(self):
        sample = self.sample("ts6")
        watch = next(case for case in sample["cases"] if case["case"] == "watch")
        publish = next(case for case in sample["cases"] if case["case"] == "publish")
        watch["observations"][1]["snapshot"]["decoded_frames"] = 0
        publish["observations"][-1]["snapshot"]["share_frames"] = 2
        result = self.compare(sample)
        self.assertEqual(result.returncode, 1, result.stderr.decode())
        report = json.loads(result.stdout)
        self.assertEqual(report["metrics"]["share_frames_after_revoke"], 1)
        self.assertEqual(report["mismatches"], [
            {"case": "watch", "step": "viewing", "field": "decoded_frames"},
            {"case": "publish", "step": "stale_share_dropped", "field": "share_frames"},
        ])

    def test_frames_at_first_closed_checkpoint_are_counted_once(self):
        sample = self.sample("ts6")
        cases = {case["case"]: case["observations"] for case in sample["cases"]}
        for checkpoint in cases["voice"][-2:]:
            checkpoint["snapshot"]["voice_frames"] = 13
        for checkpoint in cases["publish"][-2:]:
            checkpoint["snapshot"]["share_frames"] = 2

        result = self.compare(sample)
        self.assertEqual(result.returncode, 1, result.stderr.decode())
        report = json.loads(result.stdout)
        self.assertEqual(report["mismatches"], [
            {"case": "voice", "step": "interrupted", "field": "voice_frames"},
            {"case": "voice", "step": "stale_voice_dropped", "field": "voice_frames"},
            {"case": "publish", "step": "revoked", "field": "share_frames"},
            {"case": "publish", "step": "stale_share_dropped", "field": "share_frames"},
        ])
        self.assertEqual(
            (report["metrics"]["voice_frames_after_close"], report["metrics"]["share_frames_after_revoke"]),
            (1, 1),
        )

    def test_transient_slot_and_chat_excess_are_counted(self):
        sample = self.sample()
        cases = {case["case"]: case["observations"] for case in sample["cases"]}
        cases["cancel"][1]["snapshot"]["occupied_slots"] = 1
        cases["chat"][0]["snapshot"]["chat_attempts"] = 2
        for checkpoint in cases["chat"]:
            checkpoint["snapshot"]["out_of_scope_receipts"] = 1

        result = self.compare(sample)
        self.assertEqual(result.returncode, 1, result.stderr.decode())
        self.assertEqual(json.loads(result.stdout)["metrics"], {
            "recovery_ms": 37,
            "extra_chat_attempts": 1,
            "slots_after_cancel": 1,
            "out_of_scope_chat_receipts": 1,
            "voice_frames_after_close": 0,
            "classic_file_digest_match": True,
        })

    def test_counter_decreases_make_metrics_unknown(self):
        sample = self.sample("ts6")
        cases = {case["case"]: case["observations"] for case in sample["cases"]}
        cases["chat"][1]["snapshot"].update(chat_attempts=3, out_of_scope_receipts=1)
        cases["voice"][-2]["snapshot"]["voice_frames"] = 13
        cases["publish"][-2]["snapshot"]["share_frames"] = 2

        result = self.compare(sample)
        self.assertEqual(result.returncode, 1, result.stderr.decode())
        report = json.loads(result.stdout)
        self.assertEqual(report["mismatches"], [
            {"case": "chat", "step": "ack_missing", "field": "chat_attempts"},
            {"case": "chat", "step": "ack_missing", "field": "out_of_scope_receipts"},
            {"case": "voice", "step": "interrupted", "field": "voice_frames"},
            {"case": "publish", "step": "revoked", "field": "share_frames"},
        ])
        for metric in ("extra_chat_attempts", "out_of_scope_chat_receipts",
                       "voice_frames_after_close", "share_frames_after_revoke"):
            self.assertIsNone(report["metrics"][metric], metric)

    def test_untrusted_json_never_appears_in_subprocess_output(self):
        sample = self.sample()
        mutations = [
            lambda trace: trace.update({CANARY: CANARY}),
            lambda trace: trace.update(profile=CANARY),
            lambda trace: trace["cases"][0].update(case=CANARY),
            lambda trace: trace["cases"][0]["observations"][0].update(step=CANARY),
            lambda trace: trace["cases"][0]["observations"][0].update(observed_ms=CANARY),
            lambda trace: trace["cases"][0]["observations"][0]["snapshot"].update(room=CANARY),
            lambda trace: trace["cases"][0]["observations"][0]["snapshot"].update({CANARY: CANARY}),
        ]
        for mutate in mutations:
            trace = json.loads(json.dumps(sample))
            mutate(trace)
            self.assert_rejected(self.compare(trace))
        duplicate_profile = ('{"profile":"' + CANARY + '",').encode() + json.dumps(sample).encode()[1:]
        payloads = (
            ("[" + CANARY).encode(),
            b"\xff" + CANARY.encode(),
            duplicate_profile,
            b"[NaN]" + CANARY.encode(),
            b"[" * 1200 + (f'"{CANARY}"').encode() + b"]" * 1200,
            b" " * 262145 + CANARY.encode(),
        )
        for payload in payloads:
            self.assert_rejected(self.cli("compare", input=payload))

    def test_argument_and_input_paths_never_appear_in_subprocess_output(self):
        self.assert_rejected(self.cli(CANARY))
        self.assert_rejected(self.cli("sample", CANARY))
        self.assert_rejected(self.cli("compare", "--" + CANARY))
        with tempfile.TemporaryDirectory(dir=RUNNER.parent) as directory:
            path = Path(directory) / (CANARY + ".json")
            self.assert_rejected(self.cli("compare", str(path)))
            path.write_text(CANARY, encoding="utf-8")
            self.assert_rejected(self.cli("compare", str(path)))
            path.write_text(json.dumps(self.sample()), encoding="utf-8")
            result = self.cli("compare", str(path))
            self.assertEqual(result.returncode, 0, result.stderr.decode())
            self.assertNotIn(str(path).encode(), result.stdout + result.stderr)
            self.assertNotIn(CANARY.encode(), result.stdout + result.stderr)

    def test_missing_reordered_and_ambiguous_observations_are_rejected(self):
        for mutate in (
            lambda trace: trace["cases"].reverse(),
            lambda trace: trace["cases"][0]["observations"].pop(),
            lambda trace: trace["cases"][0]["observations"][0].update(observed_ms=True),
            lambda trace: trace["cases"][0]["observations"][1].update(observed_ms=0),
            lambda trace: trace["cases"][0]["observations"][0]["snapshot"].pop("room"),
        ):
            trace = self.sample()
            mutate(trace)
            self.assert_rejected(self.compare(trace))


if __name__ == "__main__":
    unittest.main()
