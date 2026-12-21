"""Rebuild the local reference codec and run synthetic Windows probes offline."""

import argparse
import hashlib
import io
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
SHA256 = "6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1"


def run(*args, env=None):
    subprocess.run(args, env=env, cwd=HERE, check=True)


def extract(archive, dest):
    with archive.open("rb") as f:
        data = f.read(20_000_000)
    if hashlib.sha256(data).hexdigest() != SHA256:
        raise ValueError("Expected the official libopus 1.6.1 source archive")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as bundle:
        if not all(m.isfile() or m.isdir() for m in bundle):
            raise ValueError("Unexpected archive entry")
        bundle.extractall(dest, filter="data")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--cmake", default="cmake")
    parser.add_argument("--paired-speech", action="store_true",
                        help="Check generated Windows speech and build the SDK adapter offline")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("Requires Windows with Visual Studio 2022 and x64 MSVC Rust")
    target = HERE / "target"
    target.mkdir(exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=target, prefix="ref-"))
    extract(args.archive, root)
    prefix = root / "install"
    build = root / "build"
    # The Android x86_64 lab compares exact Opus bytes before decoding.
    paired = ("-DOPUS_DISABLE_INTRINSICS=ON", "-DOPUS_FIXED_POINT=OFF")
    run(
        args.cmake, "-S", root / "opus-1.6.1", "-B", build,
        "-G", "Visual Studio 17 2022", "-A", "x64",
        f"-DCMAKE_INSTALL_PREFIX={prefix}",
        "-DOPUS_BUILD_SHARED_LIBRARY=OFF", "-DOPUS_BUILD_TESTING=OFF",
        "-DOPUS_BUILD_PROGRAMS=OFF", "-DOPUS_HARDENING=ON",
        *(paired if args.paired_speech else ()),
    )
    run(args.cmake, "--build", build, "--config", "Release",
        "--parallel", "2", "--target", "install")
    library = prefix / "lib" / "opus.lib"
    print("opus.lib SHA256", hashlib.sha256(library.read_bytes()).hexdigest(), flush=True)
    env = dict(os.environ, LIBOPUS_LIB_DIR=str(prefix), LIBOPUS_STATIC="1",
               LIBOPUS_NO_PKG="1", CARGO_TARGET_DIR=str(root / "rust"),
               CARGO_BUILD_TARGET="x86_64-pc-windows-msvc", CARGO_BUILD_JOBS="2")
    flags = ("--offline", "--locked", "--release")
    run("cargo", "fmt", "--check", env=env)
    if args.paired_speech:
        run("cargo", "test", *flags, "--lib", "--", "--include-ignored", env=env)
        run("cargo", "test", *flags, "--bin", "codec", "speech::", "--",
            "--include-ignored", env=env)
        run("cargo", "clippy", *flags, "--all-targets", "--", "-D", "warnings", env=env)
        manifest = HERE.parent / "windows-compat" / "Cargo.toml"
        lab = ("--offline", "--locked", "--manifest-path", manifest,
               "--features", "lab-speech")
        run("cargo", "fmt", "--manifest-path", manifest, "--check", env=env)
        run("cargo", "test", *lab, "--all-targets", env=env)
        run("cargo", "test", *lab, "--bin", "windows-compat",
            "state::synthetic::tests::both_generated_tracks_cross_capture_and_stop_on_mute",
            "--", "--ignored", "--exact", "--nocapture", env=env)
        run("cargo", "clippy", *lab, "--all-targets", "--", "-D", "warnings", env=env)
        run("cargo", "build", *lab, env=env)
        run("cargo", "build", *lab, "--example", "voice_peer", env=env)
        return
    run("cargo", "test", *flags, env=env)
    run("cargo", "clippy", *flags, "--all-targets", "--", "-D", "warnings", env=env)
    run("cargo", "run", *flags, env=env)


if __name__ == "__main__":
    main()
