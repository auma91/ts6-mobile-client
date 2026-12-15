"""Check offline Rust replays, with optional Kotlin and Android bytecode checks."""
import argparse
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "fixtures"


def verify_inputs():
    manifest = (FIXTURES / "session.sha256").read_text(encoding="utf-8").splitlines()
    paths = sorted(FIXTURES.glob("session-v*.tsv"))
    if [p.name for p in paths] != [f"session-v{version}.tsv" for version in range(1, 7)]:
        raise SystemExit("Unexpected fixture set")
    hashes = []
    for path in paths:
        # Windows may have checked out v1 before the LF attributes were added.
        canonical = path.read_bytes().replace(b"\r\n", b"\n")
        hashes.append(f"{hashlib.sha256(canonical).hexdigest()}  {path.name}")
    if manifest != hashes:
        raise SystemExit("Fixture digest mismatch. Inspect changes before updating session.sha256.")
    return paths


def replay(paths):
    result = subprocess.run(
        ["cargo", "test", "--workspace", "--all-features", "--locked", "--offline", "--", "--show-output"],
        cwd=ROOT, text=True, encoding="utf-8", stdout=subprocess.PIPE,
    )
    if result.returncode:
        sys.stderr.write(result.stdout)
        raise SystemExit(result.returncode)
    rows = []
    for line in result.stdout.splitlines():
        if line.startswith("test result:"):
            print(line)
        if line.startswith("TS6\t"):
            rows.append(line.removeprefix("TS6\t"))
    if {line.split("\t", 1)[0] for line in rows} != {str(v) for v in range(1, len(paths) + 1)}:
        raise SystemExit("Unexpected trace versions")
    for version, path in enumerate(paths, 1):
        prefix = f"{version}\t"
        actual = [line.removeprefix(prefix) for line in rows if line.startswith(prefix)]
        expected = [line.split("\t", 4)[4] for line in path.read_text(encoding="utf-8").splitlines()[1:]]
        if not expected or actual != expected * 2:
            raise SystemExit(f"Missing, reordered or mismatched snapshots in {path.name}")
        data = "".join(line + "\n" for line in actual[:len(expected)]).encode()
        print(f"v{version} {len(expected)} steps twice, snapshot SHA-256 {hashlib.sha256(data).hexdigest()}")
    return "\n".join(rows) + "\n"


def check_dex(jar, d8, platform, dexdump):
    """Build only the synthetic reader. Reject metadata warnings even if D8 exits zero."""
    command = ["java", "-cp", d8, "com.android.tools.r8.D8"]
    subprocess.run([*command, "--version"], check=True)
    out = jar.parent / "dex"
    out.mkdir()
    with tempfile.TemporaryFile() as diagnostics:
        result = subprocess.run(
            [*command, "--release", "--min-api", "26", "--lib", platform, "--output", out, jar],
            stdout=diagnostics, stderr=subprocess.STDOUT,
        )
        diagnostics.seek(0)
        message = diagnostics.read(1024).decode(errors="replace").strip()
        if result.returncode or message:
            raise SystemExit(f"D8 did not compile cleanly (exit {result.returncode}). {message}")
    dex = out / "classes.dex"
    subprocess.run([dexdump, "-c", dex], check=True)
    listing = subprocess.check_output([dexdump, "-l", "xml", dex])
    _, found, body = listing.partition(b'<class name="ContractReaderKt"')
    if not found or b'<method name="main"' not in body.partition(b"</class>")[0]:
        raise SystemExit("Missing Kotlin reader entry point in classes.dex")
    print(f"Reader DEX SHA-256 {hashlib.sha256(dex.read_bytes()).hexdigest()}")


def check_kotlin(compiler, trace, dex_tools):
    output = ROOT / "target"
    output.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        jar = Path(tmp) / "reader.jar"
        subprocess.run(
            [compiler, "fixtures/ContractReader.kt", "-Werror", "-include-runtime", "-d", str(jar)],
            cwd=ROOT, check=True,
        )
        command = ["java", "-jar", str(jar)]
        subprocess.run(command, input=trace, cwd=ROOT, text=True, check=True)
        check_kotlin_rejections(command, trace)
        if dex_tools:
            check_dex(jar, *dex_tools)


def check_kotlin_rejections(command, trace):
    lines = trace.splitlines()
    ack = next(line for line in lines if line.startswith("3\t0\t8\t8\tready\t"))
    snapshot, deltas = ack.rsplit("\t", 1)
    expiry, acceptance = deltas.split("|")
    overflow = next(line for line in lines if line.startswith("5\t0\t7\t") and line.endswith("\tresync"))
    stale = next(line for line in lines if line.startswith("5\t2\t7\t") or line.startswith("5\t2\t8\t"))
    share_overflow = next(line for line in lines if line.startswith("6\t0\t7\t") and line.endswith("\tresync"))
    share_reconnect = next(line for line in lines if line.startswith("6\t0\t8\t") and line.endswith("\tresync"))
    corruptions = [
        ("false acknowledgement", "uncertain", "accepted"),
        ("missing timeout error", "3\t13\t7\t3\treconnecting", "3\t0\t7\t3\treconnecting"),
        ("missing intermediate revision", ack, f"{snapshot}\t{acceptance}"),
        ("reordered revisions", ack, f"{snapshot}\t{acceptance}|{expiry}"),
        ("false intermediate outcome", ack,
         f"{snapshot}\t{expiry.replace('8:1:10:uncertain', '8:1:10:accepted')}|{acceptance}"),
        ("stale callback admitted", "\tdropped\t-", "\tqueued\t-"),
        ("corrupted snapshot capability evidence", "\t+:2,+:3\t", "\t+:1,+:3\t"),
        ("corrupted delta capability evidence", "~+:2,+:3~", "~+:1,+:3~"),
        ("changed move denial reason", "7:7:20:denied:1:1", "7:7:20:denied:2:1"),
        ("changed move retry condition", "~7:7:20:denied:1:1~", "~7:7:20:denied:1:4~"),
        ("invented reason for legacy move ACK", "7:12:20:denied\t", "7:12:20:denied:5:4\t"),
        ("changed picker cancellation", "7:2:2\t", "7:2:1\t"),
        ("changed broadcast failure delta", "~7:3:3", "~7:3:2"),
        ("missing move receipt after overflow", overflow, overflow.replace("7:7:20:denied:1:1,", "")),
        ("missing broadcast result after overflow", overflow, overflow.replace("\t7:5:1\t", "\t-\t")),
        ("capture reopened after overflow", overflow, overflow.replace("\toff\t", "\tlive\t")),
        ("stale command outcome admitted", stale, stale.replace("5\t2\t", "5\t0\t", 1)),
        ("missing earlier broadcast receipt after overflow", share_overflow,
         share_overflow.replace("7:1:10:broadcast:2,", "")),
        ("missing interrupted broadcast receipt on reconnect", share_reconnect,
         share_reconnect.replace(",7:8:10:broadcast:5", "")),
        ("interrupted broadcast recorded as started", "\t7:3:5\t", "\t7:3:1\t"),
        ("old schema source choice admitted", "6\t1\t7\t2\t", "6\t0\t7\t2\t"),
    ]
    for label, original, replacement in corruptions:
        corrupted = trace.replace(original, replacement, 1)
        if corrupted == trace:
            raise SystemExit(f"Negative fixture did not change the trace ({label})")
        bad = subprocess.run(command, input=corrupted, cwd=ROOT, text=True, capture_output=True)
        if not bad.returncode or "Snapshot mismatch" not in bad.stderr:
            raise SystemExit(f"Kotlin failed to reject the corrupted trace ({label})")
        print(f"Kotlin rejected {label}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kotlinc", help="Path to the installed Kotlin compiler for JVM checks")
    parser.add_argument("--dex", nargs=3, metavar=("R8_JAR", "ANDROID_JAR", "DEXDUMP"),
                        help="Verify Android bytecode for the same Kotlin reader")
    args = parser.parse_args()
    if args.dex and not args.kotlinc:
        parser.error("--dex requires --kotlinc")
    trace = replay(verify_inputs())
    if args.kotlinc:
        check_kotlin(args.kotlinc, trace, args.dex)
