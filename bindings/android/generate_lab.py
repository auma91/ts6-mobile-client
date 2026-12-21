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
INTERACTIVE_KOTLIN = "f130159d85dadada8ba4705de5a2b1d140c71cea83135f752966b256dc2f191e"
RETAINED_KOTLIN = "b9b850ae73c967ae9d4268129e9d9d88e018ffd795fd4e6e8a3b163750860011"
SPEECH_KOTLIN = "7ad471261bfc6c81c26a2bcc1a19ed1ba792590a8d0992b76992cb7d0b07bc98"


def speech_codec(archive, stage, ndk, run):
    """Rebuild the emulator's mono speech reference from the pinned archive."""
    codec = runpy.run_path(str(ROOT / "experiments/opus/verify.py"))
    codec["extract"](archive, stage)
    tools = ndk.parents[1] / "cmake/3.31.6/bin"
    cmake = tools / "cmake.exe"
    build = stage / "build"
    prefix = stage / "install"
    run(cmake, "-S", stage / "opus-1.6.1", "-B", build, "-G", "Ninja",
        f"-DCMAKE_MAKE_PROGRAM={tools / 'ninja.exe'}",
        f"-DCMAKE_TOOLCHAIN_FILE={ndk / 'build/cmake/android.toolchain.cmake'}",
        "-DANDROID_ABI=x86_64", "-DANDROID_PLATFORM=android-26",
        # Keep the random extraction directory out of codec paths and diagnostics.
        f'-DCMAKE_C_FLAGS=-ffile-prefix-map="{stage.as_posix()}=."',
        "-DCMAKE_POSITION_INDEPENDENT_CODE=ON", "-DCMAKE_BUILD_TYPE=Release",
        f"-DCMAKE_INSTALL_PREFIX={prefix}", "-DOPUS_BUILD_SHARED_LIBRARY=OFF",
        "-DOPUS_BUILD_PROGRAMS=OFF", "-DOPUS_BUILD_TESTING=OFF",
        "-DOPUS_HARDENING=ON", "-DOPUS_DISABLE_INTRINSICS=ON", "-DOPUS_FIXED_POINT=OFF")
    run(cmake, "--build", build, "--parallel", "2", "--target", "install")
    library = prefix / "lib/libopus.a"
    print("x86_64 reference SHA-256", hashlib.sha256(library.read_bytes()).hexdigest())
    return prefix


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--paired-chat", action="store_true",
                      help="Check the isolated x86_64 debug chat binding only")
    mode.add_argument("--interactive-chat", action="store_true",
                      help="Stage the isolated x86_64 retained chat debug binding")
    mode.add_argument("--retained", action="store_true",
                      help="Stage the retained muted debug binding for both Android ABIs")
    mode.add_argument("--paired-speech", type=Path, metavar="OPUS_ARCHIVE",
                      help="Check the isolated x86_64 speech binding using cached Opus 1.6.1")
    args = parser.parse_args()
    name, feature, expected = "lab", "local-ffi", KOTLIN
    if args.paired_chat:
        name, feature, expected = "paired-chat", "paired-ffi", CHAT_KOTLIN
    elif args.paired_speech is not None:
        name, feature, expected = "paired-speech", "paired-ffi,lab-speech", SPEECH_KOTLIN
    elif args.interactive_chat:
        name, feature, expected = "interactive-chat", "interactive-ffi", INTERACTIVE_KOTLIN
    elif args.retained:
        name, feature, expected = "retained", "retained-ffi", RETAINED_KOTLIN
    if sys.platform != "win32":
        raise SystemExit("Use the Windows Android build host")
    verify = runpy.run_path(str(HERE / "verify.py"))
    ndk = Path(os.environ["ANDROID_HOME"]) / "ndk/30.0.16248370"
    bin_dir = ndk / "toolchains/llvm/prebuilt/windows-x86_64/bin"
    if not (bin_dir / "llvm-ar.exe").is_file():
        raise SystemExit("Missing pinned Android NDK")

    audit = ROOT / ".audit"
    audit.mkdir(exist_ok=True)
    target = audit / f"{name}-target"
    env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="2",
               CARGO_TARGET_DIR=str(target))
    env.pop("CARGO_BUILD_TARGET", None)

    def run(*cmd):
        subprocess.run(cmd, cwd=CRATE, env=env, check=True, timeout=1200)

    run("cargo", "build", "--locked", "--offline", "--manifest-path",
        HERE.parent / "probe/Cargo.toml", "--bin", "generate", "--features", "generator")
    with tempfile.TemporaryDirectory(dir=audit) as temporary:
        stage = Path(temporary)
        if args.paired_speech is not None:
            prefix = speech_codec(args.paired_speech, stage, ndk, run)
            # audiopus_sys does not track changes to LIBOPUS_LIB_DIR. Never
            # reuse a link to a previous invocation's temporary archive.
            env["CARGO_TARGET_DIR"] = str(stage / "rust")
            env.update(LIBOPUS_LIB_DIR=str(prefix), LIBOPUS_STATIC="1", LIBOPUS_NO_PKG="1")
        paired = args.paired_chat or args.interactive_chat or args.paired_speech is not None
        abis = ("x86_64",) if paired else verify["ABIS"]
        bundle = stage / "binding"
        bundle.mkdir()
        for abi in abis:
            triple, machine = verify["ABIS"][abi]
            key = triple.replace("-", "_")
            clang = bin_dir / f"{triple}26-clang.cmd"
            env[f"CC_{key}"] = str(clang)
            env[f"AR_{key}"] = str(bin_dir / "llvm-ar.exe")
            env[f"CARGO_TARGET_{key.upper()}_LINKER"] = str(clang)
            run("cargo", "rustc", "--locked", "--offline", "--lib", "--features",
                feature, "--crate-type", "cdylib", "--target", triple)
            library = Path(env["CARGO_TARGET_DIR"]) / triple / "debug/libwindows_compat.so"
            if paired or args.retained:
                # Verify and generate against the same private staged library.
                directory = bundle / abi if args.retained else bundle
                directory.mkdir(exist_ok=True)
                library = Path(shutil.copyfile(library, directory / library.name))
                print(abi, "debug library SHA-256", hashlib.sha256(library.read_bytes()).hexdigest())
            verify["check_elf"](library.read_bytes(), machine)
            run(target / "debug/generate.exe", "generate", "--config", CRATE / "uniffi.toml",
                "--library", library, "--language", "kotlin", "--no-format",
                "--out-dir", stage / triple)
            source = stage / triple / "uniffi/windows_compat/windows_compat.kt"
            if hashlib.sha256(source.read_bytes()).hexdigest() != expected:
                raise SystemExit(f"Review changed Kotlin binding for {abi}")
            print(abi, "Kotlin SHA-256", expected)

        shutil.copyfile(source, bundle / source.name)
        # Expose the directory only after all selected ABIs passed verification.
        output = bundle.rename(audit / f"{name}-binding-{stage.name}")
        print("Verified Kotlin source", output.relative_to(ROOT) / source.name)


if __name__ == "__main__":
    main()
