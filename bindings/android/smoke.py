"""Run an already installed binding fixture on a disposable emulator."""
import os
from pathlib import Path
import re
import subprocess
import sys


def run(serial, *args, timeout=15):
    adb = Path(os.environ["ANDROID_HOME"]) / "platform-tools/adb.exe"
    result = subprocess.run([adb, "-s", serial, "shell", *args], timeout=timeout,
                            capture_output=True, text=True, errors="replace")
    if result.returncode:
        raise SystemExit("ADB failed")
    return result.stdout.strip()


def elapsed(output):
    lines = output.splitlines()
    for marker in ("INSTRUMENTATION_RESULT: fixture=passed",
                   "INSTRUMENTATION_RESULT: process64=true",
                   "INSTRUMENTATION_CODE: -1"):
        prefix = marker.split("=")[0] + "=" if "=" in marker else "INSTRUMENTATION_CODE:"
        if [line for line in lines if line.startswith(prefix)] != [marker]:
            raise SystemExit("Binding fixture failed")
    times = [v for line in lines if (v := re.fullmatch(
        r"INSTRUMENTATION_RESULT: elapsed_ms=([0-9]{1,6})", line))]
    if len(times) != 1:
        raise SystemExit("Missing or ambiguous timing")
    return int(times[0].group(1))


def main():
    serial = os.environ.get("ANDROID_SERIAL", "")
    if not re.fullmatch(r"emulator-[0-9]+", serial):
        raise SystemExit("Select an isolated emulator")
    for attempt in range(1, 4):
        if (run(serial, "getprop", "ro.kernel.qemu") != "1"
                or run(serial, "getprop", "ro.product.cpu.abi") != "x86_64"):
            raise SystemExit("Expected x86_64 emulator")
        output = run(serial, "am", "instrument", "-w", "org.ts6mobile.probe/.Smoke", timeout=135)
        print("Passed run", attempt, "elapsed_ms", elapsed(output), flush=True)


if __name__ == "__main__":
    try:
        main()
    except subprocess.TimeoutExpired:
        sys.exit("Emulator timeout. Discard the test emulator before retrying.")
