"""Build the fixture-only Windows JVM boundary from locked local inputs."""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent
STDLIB = "kotlin-stdlib-2.4.21.jar"
COROUTINES = "kotlinx-coroutines-core-jvm-1.10.2.jar"
COMPILER = "kotlin-compiler-embeddable-2.4.21-min.jar"
JNA_SHA256 = "b3a9408e7c51e08ef0e3bfcc08f443f6ec0f6191ba8cd7c18d53d2b22e5bdbc0"
KOTLIN = {
    STDLIB: "bd8250210584cb659847dce9cda660f8e9906e5def7fbebcea93dc6dcb6a88a3",
    COROUTINES: "5ca175b38df331fd64155b35cd8cae1251fa9ee369709b36d42e0a288ccce3fd",
    COMPILER: "f5aad693afc7cf4f6b3ac18895d63a1ecba3b3f0d5765b16691be29ea37fe98c",
}


def verify(path, expected):
    if hashlib.sha256(path.read_bytes()).hexdigest() != expected:
        raise SystemExit(f"Unexpected archive digest for {path.name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle-home", type=Path, required=True)
    parser.add_argument("--jna", type=Path, required=True)
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("This harness targets Windows x86_64")
    lib = args.gradle_home.resolve() / "lib"
    jna = args.jna.resolve()
    verify(jna, JNA_SHA256)
    for name, expected in KOTLIN.items():
        verify(lib / name, expected)

    with tempfile.TemporaryDirectory(prefix="ts6-jvm-") as tmp:
        out = Path(tmp)
        env = dict(os.environ, CARGO_NET_OFFLINE="true", CARGO_TARGET_DIR=str(out / "target"))

        def run(*cmd):
            subprocess.run(cmd, check=True, cwd=ROOT, env=env, timeout=600)

        build = ("cargo", "build", "--jobs", "2", "--locked", "--offline")
        run(*build, "--bin", "generate", "--features", "generator")
        run(*build, "--lib")
        native = out / "target/debug"
        dll = native / "ts6_probe.dll"
        generate = (native / "generate.exe", "generate", "--library", dll,
                    "--language", "kotlin", "--no-format")
        run(*generate, "--out-dir", out / "first")
        run(*generate, "--out-dir", out / "second")
        source = Path("uniffi/ts6_probe/ts6_probe.kt")
        kotlin = out / "first" / source
        if kotlin.read_bytes() != (out / "second" / source).read_bytes():
            raise SystemExit("Generator runs differ")
        print("Kotlin SHA-256", hashlib.sha256(kotlin.read_bytes()).hexdigest(), flush=True)
        cp = os.pathsep.join(map(str, [lib / STDLIB, lib / COROUTINES, jna]))
        jar = out / "test.jar"
        run("java", "-Xmx1024m", "-cp", lib / "*", "org.jetbrains.kotlin.cli.jvm.K2JVMCompiler",
            "-jvm-target", "21", "-no-stdlib", "-no-reflect", "-classpath", cp,
            "-d", jar, kotlin, ROOT / "ProbeTest.kt")
        run("java", "-Djna.nosys=true", f"-Djna.library.path={native}",
            "-cp", cp + os.pathsep + str(jar), "uniffi.ts6_probe.ProbeTestKt")


if __name__ == "__main__":
    main()
