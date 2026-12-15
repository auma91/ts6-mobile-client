"""Build the offline, fixture-only Android UniFFI smoke APK on Windows."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
AAR = "4dbeffffa665d97ad5aa7eee297531d3c841a86716ab7f774fd6956422b3cf38"
KOTLIN = "7b603a240593415aba486a2d8cefea468e581abb5298e36b1e256173dc8317ea"
ABIS = {"x86_64": ("x86_64-linux-android", 62), "arm64-v8a": ("aarch64-linux-android", 183)}
NATIVE = ("libts6_probe.so", "libjnidispatch.so")
# ELF64 header fields through e_phnum, skipping fields unused by this check.
ELF_HEADER = struct.Struct("<16sHHI8xQ12xHHH6x")
PROGRAM_HEADER = struct.Struct("<II6Q")
ET_DYN = 3
PT_NULL, PT_LOAD = 0, 1


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def check_elf(data, machine):
    require(len(data) >= ELF_HEADER.size, "Truncated ELF header")
    ident, kind, cpu, version, offset, header_size, size, count = ELF_HEADER.unpack_from(data)
    require(ident[:6] == b"\x7fELF\x02\x01", "Expected a little-endian 64-bit ELF")
    require(ident[6] == version == 1 and header_size == ELF_HEADER.size, "Bad ELF header")
    require(kind == ET_DYN, "Expected ET_DYN ELF type")
    require(cpu == machine, "Wrong CPU")
    # An extended program header count would require reading section headers.
    end = offset + size * count
    require(size == PROGRAM_HEADER.size and 0 < count < 0xffff and
            ELF_HEADER.size <= offset and end <= len(data), "Bad ELF program headers")
    loads = 0
    for pos in range(offset, end, size):
        kind, _, start, addr, _, file_size, mem_size, align = PROGRAM_HEADER.unpack_from(data, pos)
        if kind != PT_NULL:
            require(start + file_size <= len(data), "ELF segment exceeds file bounds")
        if kind == PT_LOAD:
            require(file_size <= mem_size, "ELF load segment exceeds its memory size")
            require(align >= 16384 and align & (align - 1) == 0 and
                    start % 16384 == addr % 16384, "Load segment lacks 16 KB alignment")
            loads += 1
    require(loads, "No load segments")


def inspect(apk, sdk):
    tools = sdk / "build-tools/36.0.0"
    subprocess.run([tools / "zipalign.exe", "-c", "-P", "16", "4", apk], check=True)
    permissions = subprocess.check_output([tools / "aapt.exe", "dump", "permissions", apk])
    require(b"uses-permission" not in permissions, "Unexpected APK permission")
    with zipfile.ZipFile(apk) as archive:
        native = [p for p in archive.namelist() if p.endswith(".so")]
        expected = [f"lib/{abi}/{name}" for abi in ABIS for name in NATIVE]
        require(sorted(native) == sorted(expected), "Unexpected native library set")
        for path in native:
            check_elf(archive.read(path), ABIS[path.split("/")[1]][1])
            print(path, archive.getinfo(path).file_size)
    print("APK SHA-256", digest(apk.read_bytes()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jna", type=Path, required=True)
    parser.add_argument("--gradle-home", type=Path, required=True)
    args = parser.parse_args()
    require(sys.platform == "win32", "Use a Windows x86-64 build host")
    sdk = Path(os.environ["ANDROID_HOME"]).resolve()
    clang = sdk / "ndk/30.0.16248370/toolchains/llvm/prebuilt/windows-x86_64/bin/clang.exe"
    gradle = args.gradle_home.resolve() / "bin/gradle.bat"
    require(clang.is_file() and gradle.is_file(), "Missing pinned NDK or Gradle")
    aar = args.jna.read_bytes()
    require(digest(aar) == AAR, "Unexpected JNA 5.17.0 AAR")
    audit = ROOT / ".audit"
    audit.mkdir(exist_ok=True)
    # Keep only the finished debug APK in the ignored directory.
    with tempfile.TemporaryDirectory(prefix="abi-") as temp:
        stage = Path(temp)
        target = stage / "target"
        project = stage / "android"
        app = project / "app"
        main_src = app / "src/main"
        java = main_src / "java"
        java.mkdir(parents=True)
        (project / "gradle").mkdir()
        for name in ("build.gradle.kts", "gradle.properties", "gradle/verification-metadata.xml"):
            shutil.copyfile(ROOT / "android" / name, project / name)
        shutil.copyfile(HERE / "settings.gradle.kts", project / "settings.gradle.kts")
        shutil.copyfile(HERE / "build.gradle.kts", app / "build.gradle.kts")
        shutil.copyfile(HERE / "AndroidManifest.xml", main_src / "AndroidManifest.xml")
        shutil.copyfile(HERE / "Smoke.kt", java / "Smoke.kt")
        shutil.copyfile(HERE.parent / "probe/ProbeTest.kt", java / "ProbeTest.kt")
        (app / "jna.aar").write_bytes(aar)

        env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE="true")
        cargo = ("cargo", "build", "-j", "2", "--locked", "--offline",
                 "--manifest-path", HERE.parent / "probe/Cargo.toml")

        def run(*cmd):
            subprocess.run(cmd, cwd=ROOT, env=env, check=True, timeout=900)

        run(*cargo, "--bin", "generate", "--features", "generator")
        for abi, (triple, _) in ABIS.items():
            key = "CARGO_TARGET_" + triple.upper().replace("-", "_")
            env[key + "_LINKER"] = str(clang)
            env[key + "_RUSTFLAGS"] = (f"-C link-arg=--target={triple}26 "
                                       "-C link-arg=-Wl,-z,max-page-size=16384")
            run(*cargo, "--release", "--lib", "--target", triple)
            library = target / triple / "release/libts6_probe.so"
            out = main_src / "jniLibs" / abi
            out.mkdir(parents=True)
            shutil.copyfile(library, out / library.name)
            run(target / "debug/generate.exe", "generate", "--library", library,
                "--language", "kotlin", "--no-format", "--out-dir", stage / triple)
            source = stage / triple / "uniffi/ts6_probe/ts6_probe.kt"
            require(digest(source.read_bytes()) == KOTLIN, "Review changed Kotlin bindings")
            shutil.copyfile(source, java / source.name)
            print(abi, "Kotlin SHA-256", KOTLIN, flush=True)

        run(gradle, "--project-dir", project, "--offline", "--console=plain",
            "--dependency-verification", "strict", ":app:assembleDebug")
        apk = app / "build/outputs/apk/debug/app-debug.apk"
        inspect(apk, sdk)
        output = Path(tempfile.mkdtemp(prefix="probe-", dir=audit)) / "probe-debug.apk"
        shutil.copyfile(apk, output)
        print("Verified fixture APK", output.relative_to(ROOT), flush=True)


if __name__ == "__main__":
    main()
