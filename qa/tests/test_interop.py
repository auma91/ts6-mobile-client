import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


RUNNER = Path(__file__).resolve().parents[1] / "interop.py"
CANARY = "PRIVATE-INTEROP-CANARY-4F302"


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
            b"Usage: interop.py sample {ts3|ts6} or interop.py compare [FILE]",
        ))

    def test_both_profiles_replay_deterministically(self):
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

    def test_late_recovery_and_post_close_voice_are_counted(self):
        sample = self.sample()
        recovery = next(obs for obs in sample["cases"][0]["observations"] if obs["step"] == "recovered")
        recovery["observed_ms"] += 200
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
