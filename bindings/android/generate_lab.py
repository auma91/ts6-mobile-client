"""Generate and check the local Android session binding. Never install or connect."""

import argparse
import hashlib
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
CRATE = ROOT / "experiments/windows-compat"
KOTLIN = "ca9a75353f8b175d297d1bb5c3a376443728be8abac0f1cc464b28b2a51e0aae"
CHAT_KOTLIN = "19bd7d18004f88ab963f26c9b6b9aef629021c18f52814a25d42dba7ed684272"


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--paired-chat", action="store_true",
                        help="Check the isolated x86_64 debug chat binding only")
    paired = parser.parse_args().paired_chat
    feature = "paired-ffi" if paired else "local-ffi"
    expected = CHAT_KOTLIN if paired else KOTLIN
    if sys.platform != "win32":
        raise SystemExit("Use the Windows Android build host")
    verify = runpy.run_path(str(HERE / "verify.py"))
    bin_dir = (Path(os.environ["ANDROID_HOME"]) / "ndk/30.0.16248370"
               / "toolchains/llvm/prebuilt/windows-x86_64/bin")
    if not (bin_dir / "llvm-ar.exe").is_file():
        raise SystemExit("Missing pinned Android NDK")

    audit = ROOT / ".audit"
    audit.mkdir(exist_ok=True)
    target = audit / ("paired-chat-target" if paired else "lab-target")
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="2",
               CARGO_TARGET_DIR=str(target))
    env.pop("CARGO_BUILD_TARGET", None)

    def run(*cmd):
        subprocess.run(cmd, cwd=CRATE, env=env, check=True, timeout=1200)

    run("cargo", "build", "--locked", "--offline", "--manifest-path",
        HERE.parent / "probe/Cargo.toml", "--bin", "generate", "--features", "generator")
    with tempfile.TemporaryDirectory(dir=audit) as temporary:
        stage = Path(temporary)
        abis = ("x86_64",) if paired else verify["ABIS"]
        for abi in abis:
            triple, machine = verify["ABIS"][abi]
            key = triple.replace("-", "_")
            clang = bin_dir / f"{triple}26-clang.cmd"
            env[f"CC_{key}"] = str(clang)
            env[f"AR_{key}"] = str(bin_dir / "llvm-ar.exe")
            env[f"CARGO_TARGET_{key.upper()}_LINKER"] = str(clang)
            run("cargo", "rustc", "--locked", "--offline", "--lib", "--features",
                feature, "--crate-type", "cdylib", "--target", triple)
            library = target / triple / "debug/libwindows_compat.so"
            if paired:
                # Verify and generate against the same private staged library.
                library = Path(shutil.copyfile(library, stage / library.name))
            verify["check_elf"](library.read_bytes(), machine)
            run(target / "debug/generate.exe", "generate", "--config", CRATE / "uniffi.toml",
                "--library", library, "--language", "kotlin", "--no-format",
                "--out-dir", stage / triple)
            source = stage / triple / "uniffi/windows_compat/windows_compat.kt"
            if hashlib.sha256(source.read_bytes()).hexdigest() != expected:
                raise SystemExit(f"Review changed Kotlin binding for {abi}")
            print(abi, "Kotlin SHA-256", expected)

        output_prefix = "paired-chat-binding-" if paired else "lab-binding-"
        output = Path(tempfile.mkdtemp(prefix=output_prefix, dir=audit))
        shutil.copyfile(source, output / source.name)
        if paired:
            shutil.copyfile(library, output / library.name)
            print(abi, "debug library SHA-256", hashlib.sha256(library.read_bytes()).hexdigest())
        print("Verified Kotlin source", output.relative_to(ROOT) / source.name)


if __name__ == "__main__":
    main()
