# Android binding smoke test

This standalone debug experiment packages the same [synthetic Rust and Kotlin
fixture](../probe/README.md) as the Windows JVM test. The preview and product
never depend on the harness. It has no activities, launcher or requested permissions.
Keep generated sources, archives, signing material and APKs out of Git.

## Rebuild on Windows

Use JDK 21, Python 3.12 or newer, Gradle 9.9.4 and the repository Rust toolchain.
Set `ANDROID_HOME` to the SDK with API 37, build tools 36.0.0 and NDK
30.0.16248370. Use a trusted Gradle installation and a cache populated by
the [preview build](../../android/README.md). No new repositories are needed.
Acquire the locked Rust inputs once. Keep the
[JNA 5.17.0 Android archive](https://repo.maven.apache.org/maven2/net/java/dev/jna/jna/5.17.0/jna-5.17.0.aar)
in an ignored folder. The expected SHA-256 is
`4dbeffffa665d97ad5aa7eee297531d3c841a86716ab7f774fd6956422b3cf38`.
Review [JNA terms](https://github.com/java-native-access/jna/blob/5.17.0/LICENSE)
and the JVM probe's dependency and notice requirements before any distribution.

```powershell
rustup target add aarch64-linux-android x86_64-linux-android
cargo fetch --locked --manifest-path bindings/probe/Cargo.toml
python -B bindings/android/verify.py --gradle-home $env:GRADLE_HOME --jna .audit/android-abi/jna-5.17.0.aar
```

The script starts in a clean temporary folder. It builds the generator for Windows,
cross-compiles both libraries for Android API 26 or newer and checks that both
generate the expected Kotlin hash. It copies the Android plugin pins and verification
metadata into an isolated build, applies strict dependency verification offline and
builds a debug APK. It checks the final permission list, ABI and library set,
ELF load alignment and APK alignment using the
[Android page size guidance](https://developer.android.com/guide/practices/page-sizes).
Use only the output path printed by a successful run.

## Run on an isolated test emulator

Choose a disposable API 37 x86_64 emulator without accounts or private data.
Set `ANDROID_SERIAL` to its serial and `$apk` to the printed path. Use a fresh
emulator for each APK so a failed install cannot leave a previous probe in use.

```powershell
adb -s $env:ANDROID_SERIAL install $apk
if ($LASTEXITCODE) { throw 'Probe install failed' }
foreach ($run in 1..3) {
    $lines = adb -s $env:ANDROID_SERIAL shell am instrument -w org.ts6mobile.probe/.Smoke
    if ($LASTEXITCODE -or $lines -notcontains 'INSTRUMENTATION_RESULT: fixture=passed' -or
        $lines -notcontains 'INSTRUMENTATION_RESULT: process64=true' -or
        $lines -notcontains 'INSTRUMENTATION_CODE: -1') { throw 'Binding smoke test failed' }
    $lines | Select-String 'elapsed_ms='
}
```

A passing invocation verifies ordered delivery of 10,000 placements, overflow
recovery followed by a new delta, 100 cancellations, close with a pending read,
repeat shutdown and release of tracked waits, instances and continuations.
The elapsed time includes native setup and every assertion. It is not a throughput
or latency budget. Inspect peak memory separately. A successful emulator run
cannot establish physical ARM64 operation, 16 KB runtime behavior, production
lifecycle safety or live compatibility.
