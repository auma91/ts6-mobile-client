"""Offline resource and routing tests. No processes or model calls."""
import unittest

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
