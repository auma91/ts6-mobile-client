"""Generate and check the local Android session binding. Never install or connect."""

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


def main():
    if sys.platform != "win32":
        raise SystemExit("Use the Windows Android build host")
    verify = runpy.run_path(str(HERE / "verify.py"))
    bin_dir = (Path(os.environ["ANDROID_HOME"]) / "ndk/30.0.16248370"
               / "toolchains/llvm/prebuilt/windows-x86_64/bin")
    if not (bin_dir / "llvm-ar.exe").is_file():
        raise SystemExit("Missing pinned Android NDK")

    audit = ROOT / ".audit"
    audit.mkdir(exist_ok=True)
    target = audit / "lab-target"
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="2",
               CARGO_TARGET_DIR=str(target))
    env.pop("CARGO_BUILD_TARGET", None)

    def run(*cmd):
        subprocess.run(cmd, cwd=CRATE, env=env, check=True, timeout=1200)

    run("cargo", "build", "--locked", "--offline", "--manifest-path",
        HERE.parent / "probe/Cargo.toml", "--bin", "generate", "--features", "generator")
    with tempfile.TemporaryDirectory(dir=audit) as temporary:
        stage = Path(temporary)
        for abi, (triple, machine) in verify["ABIS"].items():
            key = triple.replace("-", "_")
            clang = bin_dir / f"{triple}26-clang.cmd"
            env[f"CC_{key}"] = str(clang)
            env[f"AR_{key}"] = str(bin_dir / "llvm-ar.exe")
            env[f"CARGO_TARGET_{key.upper()}_LINKER"] = str(clang)
            run("cargo", "rustc", "--locked", "--offline", "--lib", "--features",
                "local-ffi", "--crate-type", "cdylib", "--target", triple)
            library = target / triple / "debug/libwindows_compat.so"
            verify["check_elf"](library.read_bytes(), machine)
            run(target / "debug/generate.exe", "generate", "--config", CRATE / "uniffi.toml",
                "--library", library, "--language", "kotlin", "--no-format",
                "--out-dir", stage / triple)
            source = stage / triple / "uniffi/windows_compat/windows_compat.kt"
            if hashlib.sha256(source.read_bytes()).hexdigest() != KOTLIN:
                raise SystemExit(f"Review changed Kotlin binding for {abi}")
            print(abi, "Kotlin SHA-256", KOTLIN)

        output = Path(tempfile.mkdtemp(prefix="lab-binding-", dir=audit))
        shutil.copyfile(source, output / source.name)
        print("Verified Kotlin source", output.relative_to(ROOT) / source.name)


if __name__ == "__main__":
    main()
