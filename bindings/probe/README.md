# Windows JVM binding experiment

This isolated workspace exercises the real Rust session facade through generated Kotlin.
Its fixture transport, keys and clock have no server or device access. Keep the probe,
generated code and native libraries out of product builds. The application workspace
has no dependency on this experiment.

## Reproduce on Windows x86-64

Use the repository Rust toolchain, Python 3.12 or newer, a JDK 21 on PATH and a
trusted Gradle 9.9.4 distribution. The Kotlin compiler uses that distribution's
library classpath. The verifier checks the compiler, standard library and coroutine
archive digests. It does not authenticate the entire distribution.

Use the [JNA 5.17.0 JVM jar](https://repo.maven.apache.org/maven2/net/java/dev/jna/jna/5.17.0/jna-5.17.0.jar)
from Maven Central in a private ignored folder. The pinned SHA-256 is
`b3a9408e7c51e08ef0e3bfcc08f443f6ec0f6191ba8cd7c18d53d2b22e5bdbc0`.
Acquire the locked crates once. From the checkout root run the following in PowerShell
with the local paths of your verified Gradle installation and jar.

```powershell
cargo fetch --locked --manifest-path bindings/probe/Cargo.toml
python -B bindings/probe/verify.py --gradle-home $env:GRADLE_HOME --jna .audit/jvm/jna-5.17.0.jar
```

The verifier builds offline in a fresh temporary target, generates twice from the
same DLL and requires byte equality. It compiles the result with the Kotlin test
before running it on the JVM. Three Kotlin warnings in generated helpers were
observed with this toolchain. A changed hash warrants investigation even if both
runs agree.

## Interpretation

A Windows debug run produced Kotlin SHA-256
`7b603a240593415aba486a2d8cefea468e581abb5298e36b1e256173dc8317ea`.
10,000 distinct channel placements in 625 batches took 301 ms in one local sample.
The timer includes publishing, reading and validating batches. It excludes startup
and compilation. Do not infer mobile latency or memory budgets from that sample.

Each delta carries its actual channel ID, checked in strict ascending order.
Overflow must recover channel 10100 at revision 10101. The next delta must
deliver channel 10101 at revision 10102. Each of 100 cancelled
waits must retire the native subscription and restore the Kotlin continuation count
after resync. No cancelled read may resume normally. Closing during a wait must
wake it, make subsequent writes fail and tolerate repeated shutdown and handle
disposal. The counters cover probe instances, pending reads and generated
continuations only. They do not constitute a complete heap leak check.

## Decision for Kotlin

Use UniFFI 0.30.0 for the next Kotlin integration. The generated interface
preserves ordering and supports cancellation and explicit disposal across
the boundary. There was no need for a separate C interface in this experiment.

On Windows integration revisions c788095 (JVM) and 0086012 (Android), both
Android ABIs produced the same Kotlin digest as the JVM. The repeated JVM
sample took 359 ms for the ordered batches. The [Android debug
probe](../android/README.md) packaged ARM64 and x86_64 libraries and passed
the ELF and APK alignment checks. Its 3,281,368-byte APK includes the test
harness. Three complete instrumented runs on an API 37 x86_64 emulator with
4 KB pages took 1,417, 1,313 and 1,422 ms. Each run passed ordered delivery,
resync, cancellation and shutdown checks. These timings cover different work
from the JVM sample.

Check [UniFFI licensing](https://github.com/mozilla/uniffi-rs/blob/v0.30.0/LICENSE),
[JNA licensing](https://github.com/java-native-access/jna/blob/5.17.0/LICENSE),
transitive notices and generated output before distribution. Physical ARM64,
16 KB runtime, lifecycle and memory measurements remain open. See
[issue #5](https://github.com/auma91/ts6-mobile-client/issues/5).
