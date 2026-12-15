"""Offline resource and routing tests. No processes or model calls."""
from io import StringIO
import json
import sys
import unittest
from unittest.mock import patch

import worker_pool
from worker_pool import plan


class WorkerPool(unittest.TestCase):
    def calculate(self, **changes):
        context = dict(writers=0, reviewers=0, astra_writers=0, builds=0, ready=8,
                       complex_ready=2, reviews_due=2, clean_batches=4, failures=0,
                       verified=True, astra_verified=True,
                       host=dict(cpu=25, free_gib=14, disk_gib=590))
        return plan(**{**context, **changes})

    def test_ramp_and_shared_count(self):
        for batches, expected in [(0, 4), (1, 4), (2, 6), (3, 6), (4, 8), (20, 8)]:
            result = self.calculate(clean_batches=batches, writers=2, reviewers=1, astra_writers=1)
            self.assertEqual(result["limit"], expected)
            self.assertEqual(result["add_reviewers"], min(2, expected - 3))
            self.assertEqual(result["add_astra_writers"], int(expected > 4))
            self.assertEqual(sum(n for k, n in result.items() if k.startswith("add_")), expected - 3)

    def test_no_unnecessary_work_or_reserved_idle_slots(self):
        idle = self.calculate(ready=0, complex_ready=0, reviews_due=0)
        self.assertEqual(sum(n for k, n in idle.items() if k.startswith("add_")), 0)
        coding = self.calculate(reviews_due=0, complex_ready=8)
        self.assertEqual((coding["add_astra_writers"], coding["add_sol_writers"]), (2, 6))

    def test_pressure_and_recovery(self):
        for cpu, ram, disk, want in [(20,14,590,8), (50,9,590,6), (80,14,590,4),
                                     (92,9,590,0), (30,3,590,0), (30,20,9,0)]:
            result = self.calculate(host=dict(cpu=cpu, free_gib=ram, disk_gib=disk), writers=4)
            self.assertEqual(result["limit"], want)
            self.assertEqual(result["active"], 4)
            if want <= 4:
                self.assertEqual(sum(n for k, n in result.items() if k.startswith("add_")), 0)
        self.assertEqual(self.calculate(host=None)["limit"], 4)
        self.assertEqual(self.calculate(builds=2)["free_build_slots"], 0)

    def test_only_sol_fills_an_unavailable_astra_slot(self):
        result = self.calculate(astra_verified=False)
        self.assertEqual((result["add_astra_writers"], result["add_sol_writers"]), (0, 6))
        self.assertEqual(self.calculate(writers=2, astra_writers=2)["add_astra_writers"], 0)
        self.assertEqual(self.calculate(complex_ready=0)["add_astra_writers"], 0)

    def test_no_admission_after_routing_failures(self):
        for args in (dict(verified=False), dict(failures=1), dict(failures=20), dict(writers=3, astra_writers=3)):
            result = self.calculate(**args)
            self.assertEqual(result["limit"], 0)
            self.assertEqual(sum(n for k, n in result.items() if k.startswith("add_")), 0)
            self.assertIn(result["probe_after_seconds"], range(30, 601))

    def test_counts_are_consistent(self):
        for args in (dict(ready=-1), dict(ready=1, complex_ready=2), dict(astra_writers=1),
                     dict(writers=True), dict(host=dict(cpu=105, free_gib=9, disk_gib=60))):
            with self.assertRaises(ValueError):
                self.calculate(**args)

    def test_pool_never_oversubscribes(self):
        for writers in range(10):
            for reviewers in range(10):
                for due in (0, 2, 9):
                    result = self.calculate(writers=writers, reviewers=reviewers, reviews_due=due)
                    free = max(0, 8 - writers - reviewers)
                    self.assertEqual(result["add_reviewers"], min(due, free))
                    self.assertLessEqual(sum(n for k, n in result.items() if k.startswith("add_")), free)


class WorkerPoolCli(unittest.TestCase):
    argv = ["worker_pool.py", "--writers", "0", "--reviewers", "0", "--ready", "8",
            "--reviews-due", "0", "--clean-batches", "4", "--failures", "0",
            "--astra-writers", "0", "--complex-ready", "0", "--builds", "0", "--verified"]

    def test_non_windows_rejects_without_sampling_or_planning(self):
        for platform in ("linux", "darwin"):
            with (
                self.subTest(platform=platform),
                patch.object(sys, "platform", platform),
                patch.object(sys, "argv", self.argv),
                patch.object(sys, "stderr", StringIO()) as stderr,
                patch.object(sys, "stdout", StringIO()) as stdout,
                patch.object(worker_pool, "windows_sample", return_value=None) as sample,
                patch.object(worker_pool, "plan", return_value={}) as calculate,
            ):
                with self.assertRaises(SystemExit) as error:
                    worker_pool.main()
                self.assertEqual(error.exception.code, 2)
                self.assertIn("only supported on Windows", stderr.getvalue())
                self.assertEqual(stdout.getvalue(), "")
                sample.assert_not_called()
                calculate.assert_not_called()

    def test_windows_uses_sample_or_caps_at_four_if_unavailable(self):
        host = dict(cpu=25, free_gib=14, disk_gib=590)
        for sample_error, expected_host, expected_limit in ((None, host, 8), (OSError, None, 4)):
            with (
                self.subTest(sample_error=sample_error),
                patch.object(sys, "platform", "win32"),
                patch.object(sys, "argv", self.argv),
                patch.object(sys, "stdout", StringIO()) as stdout,
                patch.object(worker_pool, "windows_sample", return_value=host, side_effect=sample_error) as sample,
            ):
                worker_pool.main()
                sample.assert_called_once_with()
                result = json.loads(stdout.getvalue())
                self.assertEqual(result["host"], expected_host)
                self.assertEqual(result["limit"], expected_limit)
