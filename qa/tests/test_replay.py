import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from qa.replay import MockSession, voice_schedule


QA = Path(__file__).resolve().parents[1]
CANARY = "PRIVATE-REPLAY-CANARY-904A"


def cases(catalogue):
    return {case["case"]: case for case in catalogue["cases"]}


def step(catalogue, case, name):
    return next(item for item in cases(catalogue)[case]["steps"] if item["step"] == name)


class ReplayTests(unittest.TestCase):
    def setUp(self):
        directory = self.enterContext(tempfile.TemporaryDirectory(dir=QA))
        self.runner = Path(directory) / (CANARY + ".py")
        shutil.copyfile(QA / "interop.py", self.runner)
        shutil.copyfile(QA / "replay.py", self.runner.with_name("replay.py"))
        self.catalogue = self.runner.parent / "fixtures" / "scenarios.json"
        self.catalogue.parent.mkdir()
        self.original = (QA / "fixtures" / "scenarios.json").read_bytes()
        self.catalogue.write_bytes(self.original)

    def cli(self, *args, payload=None, seed="1"):
        return subprocess.run(
            [sys.executable, "-B", str(self.runner), *args],
            input=payload, capture_output=True, check=False, timeout=10,
            env={**os.environ, "PYTHONHASHSEED": seed},
        )

    def mutate(self, change):
        catalogue = json.loads(self.original)
        change(catalogue)
        self.catalogue.write_text(json.dumps(catalogue), encoding="utf-8")

    def replay(self, profile="ts6", **kwargs):
        result = self.cli("replay", profile, **kwargs)
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(result.stderr, b"")
        self.assertNotIn(CANARY.encode(), result.stdout)
        return result.stdout

    def test_profiles_produce_deterministic_traces_and_reports(self):
        for profile, checkpoints in (("ts3", 21), ("ts6", 27)):
            with self.subTest(profile=profile):
                first = self.replay(profile, seed="1")
                second = self.replay(profile, seed="73")
                self.assertEqual(first, second)
                reports = [self.cli("compare", payload=trace) for trace in (first, second)]
                self.assertTrue(all(report.returncode == 0 and not report.stderr for report in reports))
                self.assertEqual(reports[0].stdout, reports[1].stdout)
                report = json.loads(reports[0].stdout)
                self.assertEqual(report["checkpoints"], checkpoints)
                self.assertEqual(report["live_interoperability"], "unverified")
                metrics = {
                    "recovery_ms": 37, "extra_chat_attempts": 0, "voice_frames_after_close": 0,
                    "slots_after_cancel": 0, "out_of_scope_chat_receipts": 0, "classic_file_digest_match": True,
                }
                if profile == "ts6":
                    metrics["share_frames_after_revoke"] = 0
                self.assertEqual(report["metrics"], metrics)

    def test_replay_works_without_sample_or_expectations(self):
        # The isolated runner has no sample file. Strip even the oracle's field names.
        baseline = self.replay()

        def strip_expectations(catalogue):
            for case in catalogue["cases"]:
                for checkpoint in case["steps"]:
                    del checkpoint["expect"]

        self.mutate(strip_expectations)
        self.assertEqual(self.replay(), baseline)

    def test_missing_unknown_and_sensitive_fixture_data_is_rejected(self):
        def remove_all_stimuli(catalogue):
            for case in catalogue["cases"]:
                for checkpoint in case["steps"]:
                    del checkpoint["stimulus"]

        mutations = (
            remove_all_stimuli,
            lambda doc: cases(doc)["voice"].pop("network_faults"),
            lambda doc: cases(doc)["voice"]["network_faults"]["delay_ms_by_marker_index"].clear(),
            lambda doc: cases(doc)["voice"]["network_faults"]["drop_marker_indices"].append(255),
            lambda doc: cases(doc)["voice"]["network_faults"].update({CANARY: 1}),
            lambda doc: step(doc, "session", "connected")["stimulus"].clear(),
            lambda doc: step(doc, "session", "connected")["stimulus"][0].__setitem__(1, CANARY),
            lambda doc: step(doc, "session", "connected")["stimulus"][0].__setitem__(3, CANARY),
            lambda doc: step(doc, "session", "connected")["observe"].append(CANARY),
        )
        for change in mutations:
            with self.subTest(mutation=change):
                self.mutate(change)
                result = self.cli("replay", "ts6")
                self.assertEqual((result.returncode, result.stdout), (2, b""))
                self.assertEqual(result.stderr.strip(), b"Rejected interoperability input.")
                self.assertNotIn(CANARY.encode(), result.stdout + result.stderr)

    def test_changed_stimuli_and_faults_change_compared_state(self):
        mutations = (
            ("session", "denied_move", "room",
             lambda doc: step(doc, "session", "denied_move")["stimulus"][0].__setitem__(2, "voice")),
            ("session", "recovered", "group_preserved",
             lambda doc: step(doc, "session", "recovered")["stimulus"][0].__setitem__(3, "guest")),
            ("cancel", "connecting", "connection",
             lambda doc: step(doc, "cancel", "connecting")["stimulus"][0].__setitem__(2, 40)),
            ("cancel", "cancelled", "occupied_slots",
             lambda doc: step(doc, "cancel", "cancelled")["stimulus"].__setitem__(0, [0, "ptt", False])),
            ("chat", "ack_missing", "result",
             lambda doc: step(doc, "chat", "ack_missing")["stimulus"][0].__setitem__(4, 5)),
            ("chat", "ack_missing", "result",
             lambda doc: step(doc, "chat", "ack_missing").update(settle_ms=20)),
            ("chat", "no_replay", "channel_receipts",
             lambda doc: step(doc, "chat", "no_replay")["stimulus"][-1].__setitem__(2, 3)),
            ("voice", "ptt_active", "peer_voice_markers",
             lambda doc: cases(doc)["voice"]["network_faults"]["drop_marker_indices"].pop()),
            ("voice", "ptt_active", "peer_voice_markers",
             lambda doc: cases(doc)["voice"]["network_faults"]["delay_ms_by_marker_index"].update({"4": 110})),
            ("voice", "interrupted", "voice_frames",
             lambda doc: step(doc, "voice", "interrupted")["stimulus"].pop(0)),
            ("files", "retried", "file_matches",
             lambda doc: step(doc, "files", "retried")["stimulus"][-1].__setitem__(2, 0)),
            ("watch", "source_left", "decoded_frames",
             lambda doc: step(doc, "watch", "source_left")["stimulus"].pop(0)),
            ("publish", "stale_share_dropped", "share_frames",
             lambda doc: step(doc, "publish", "revoked")["stimulus"].pop()),
        )
        for case, name, field, change in mutations:
            with self.subTest(case=case, step=name, field=field):
                self.mutate(change)
                result = self.cli("compare", payload=self.replay())
                self.assertEqual(result.returncode, 1, result.stderr.decode())
                self.assertIn({"case": case, "step": name, "field": field}, json.loads(result.stdout)["mismatches"])

    def test_recovery_metric_uses_simulated_reply_time(self):
        self.mutate(lambda doc: step(doc, "session", "recovered")["stimulus"][0].__setitem__(2, 53))
        result = self.cli("compare", payload=self.replay())
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(json.loads(result.stdout)["metrics"]["recovery_ms"], 53)

    def test_recovery_duration_measures_connect_to_ready_only(self):
        for offset, later in ((20, False), (0, True), (20, True)):
            def change(doc):
                events = step(doc, "session", "recovered")["stimulus"]
                events[0][0] = offset
                if later:
                    events.append([80, "focus", True])

            self.mutate(change)
            for profile in ("ts3", "ts6"):
                with self.subTest(profile=profile, offset=offset, later=later):
                    result = self.cli("compare", payload=self.replay(profile))
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(json.loads(result.stdout)["metrics"]["recovery_ms"], 37)

    def test_peer_arrival_order_and_times_use_the_voice_fault_schedule(self):
        schedule = cases(json.loads(self.original))["voice"]["network_faults"]

        def arrivals():
            session = MockSession("ts6", voice_schedule(schedule))
            session.connect(0, "member", "voice")
            session.clock.dispatch_through(0)
            session.mic_permission(True)
            session.ptt(True)
            session.voice_burst(0, 12)
            session.clock.dispatch_through(60)
            self.assertEqual(session.voice_frames, 12)
            return session.voice_arrivals

        self.assertEqual(arrivals(), [
            (0, 0), (1, 1), (2, 2), (4, 5), (6, 6), (8, 8), (9, 9), (11, 11), (17, 7), (35, 4),
        ])
        schedule["delay_ms_by_marker_index"]["7"] = 1
        schedule["reorder_pair"] = [0, 1]
        changed = arrivals()
        self.assertEqual(changed[:2], [(0, 1), (1, 0)])
        self.assertIn((8, 7), changed)

    def test_late_move_cannot_cross_a_connection_epoch(self):
        session = MockSession("ts6")
        session.connect(0, "member", "voice")
        session.clock.dispatch_through(0)
        session.clock.later(10, session.move_reply, session.epoch, "locked", True)
        session.link_lost()
        session.connect(2, "member", "lobby")
        session.clock.dispatch_through(10)
        self.assertEqual((session.epoch, session.connection, session.room), (2, "ready", "lobby"))


if __name__ == "__main__":
    unittest.main()
