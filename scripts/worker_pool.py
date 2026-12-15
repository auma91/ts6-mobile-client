"""Size the next Windows dispatch. The single coordinator owns the active counts."""
import argparse
import ctypes
import json
from pathlib import Path
import shutil
import sys
import time

MAX_WORKERS = 8
MAX_ASTRA = 2
MAX_BUILDS = 2


def host_limit(cpu, free_gib, disk_gib):
    """Conservative thresholds for this project's Windows build host."""
    if not (0 <= cpu <= 100 and free_gib >= 0 and disk_gib >= 0):
        raise ValueError("Invalid resource sample")
    if cpu >= 90 or free_gib < 4 or disk_gib < 10:
        return 0
    if cpu >= 75 or free_gib < 8 or disk_gib < 20:
        return 4
    if cpu >= 60 or free_gib < 12 or disk_gib < 40:
        return 6
    return MAX_WORKERS


def windows_sample():
    # GetSystemTimes includes idle time in kernel time. Use two readings
    # instead of inferring capacity from the number of installed cores.
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)

    def times():
        idle, system, user = (ctypes.c_uint64() for _ in range(3))
        if not kernel.GetSystemTimes(ctypes.byref(idle), ctypes.byref(system), ctypes.byref(user)):
            raise ctypes.WinError(ctypes.get_last_error())
        return idle.value, system.value + user.value

    class Memory(ctypes.Structure):
        _fields_ = [("length", ctypes.c_uint32), ("load", ctypes.c_uint32),
                    ("total", ctypes.c_uint64), ("available", ctypes.c_uint64),
                    ("other", ctypes.c_uint64 * 5)]

    idle, total = times()
    time.sleep(1)
    idle2, total2 = times()
    if total2 <= total:
        raise OSError("No CPU sample available")
    memory = Memory()
    memory.length = ctypes.sizeof(memory)
    if not kernel.GlobalMemoryStatusEx(ctypes.byref(memory)):
        raise ctypes.WinError(ctypes.get_last_error())
    return dict(cpu=round(100 * (1 - (idle2 - idle) / (total2 - total)), 1),
                free_gib=round(memory.available / 2**30, 2),
                disk_gib=round(shutil.disk_usage(Path(__file__).resolve().parent).free / 2**30, 1))


def plan(*, writers, reviewers, ready, reviews_due, clean_batches, failures, verified,
         astra_writers, complex_ready, builds, astra_verified, host):
    """All ready counts exclude work already assigned. Astra counts are subsets."""
    counts = (writers, reviewers, ready, reviews_due, clean_batches, failures,
              astra_writers, complex_ready, builds)
    if any(type(n) is not int or n < 0 for n in counts):
        raise ValueError("Counts must be nonnegative integers")
    if astra_writers > writers or complex_ready > ready:
        raise ValueError("Astra and complex work must be included in the writer counts")
    # Grow only after verified batches. Never cancel workers when the limit falls.
    ramp = 4 if clean_batches < 2 else 6 if clean_batches < 4 else MAX_WORKERS
    limit = min(ramp, host_limit(**host) if host is not None else 4)
    if verified is not True or failures or astra_writers > MAX_ASTRA:
        limit = 0
    free = max(0, limit - writers - reviewers)
    reviews = min(free, reviews_due)
    new = min(ready, free - reviews)
    astra = min(new, complex_ready, max(0, MAX_ASTRA - astra_writers)) if astra_verified is True else 0
    return dict(limit=limit, active=writers + reviewers, add_reviewers=reviews,
                add_sol_writers=new - astra, add_astra_writers=astra,
                free_build_slots=max(0, MAX_BUILDS - builds) if limit > 0 else 0,
                probe_after_seconds=0 if limit else min(600, 30 * 2**min(5, max(0, failures - 1))))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("writers", "reviewers", "ready", "reviews-due", "clean-batches", "failures",
                 "astra-writers", "complex-ready", "builds"):
        parser.add_argument("--" + name, type=int, required=True)
    parser.add_argument("--verified", action="store_true", help="Sol route and sandbox verified")
    parser.add_argument("--astra-verified", action="store_true", help="Astra writer route verified")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("The worker pool calculator is only supported on Windows")
    try:
        host = windows_sample()
    except OSError:
        host = None
    try:
        print(json.dumps(dict(host=host, **plan(host=host, **vars(args)))))
    except ValueError as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
