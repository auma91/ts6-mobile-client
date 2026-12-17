# Muted admission lab

Use one retained `SerializedAdmission(LabAdmission(recordForAttempt))` per lab
session host. Supply a fresh, owned byte array for each explicit open or null
if unavailable. The adapter transfers indexed scalar bytes to a single-use
native input. It destroys the input and wipes the caller array. Only confirmed
mute and the initial roster with local placement reach the UI.

## Reproduce the offline JVM check

Start at the repository root with a clean temporary directory in `$labStage`.
Use the [Android preview setup](../../../android/README.md) with JDK 21,
`ANDROID_HOME`, NDK 30.0.16248370, Python 3.12 or later and both Rust Android
targets from the [binding setup](../README.md). Verify the JNA 5.17.0 AAR
against the SHA-256 there and set `$jna` to its absolute path. Populate the
Gradle cache as described in the preview setup. Stop on any command failure.

Export the reviewed session host, Rust adapter and generator from the same
revision. Keep this checkout's Kotlin sources and tests separate.

```powershell
$lab = (Resolve-Path bindings/android/lab).Path
git archive --format=tar --output="$labStage/source.tar" 0d7f937760a084f050e20f48ae52c4c6f72ec12c
tar -xf "$labStage/source.tar" -C "$labStage"
Push-Location "$labStage"
```

If the Rust crates are missing locally, prefetch the locked inputs once.

```powershell
cargo fetch --locked --manifest-path bindings/probe/Cargo.toml
cargo fetch --locked --manifest-path experiments/windows-compat/Cargo.toml
```

Build and generate offline. The script checks the ELF files at
`.audit/lab-target/<target>/debug/libwindows_compat.so` and requires the
same Kotlin SHA-256 on x86_64 and arm64-v8a. Use only the output of this run.

```powershell
python -IB bindings/android/generate_lab.py
if ($LASTEXITCODE) { throw "Binding generation failed" }
$source = @(Get-ChildItem .audit/lab-binding-*/windows_compat.kt)
if ($source.Count -ne 1 -or (Get-FileHash $source[0].FullName).Hash -ne 'ca9a75353f8b175d297d1bb5c3a376443728be8abac0f1cc464b28b2a51e0aae') {
    throw "Unexpected generated source"
}
$app = "android/app"
$dest = New-Item -ItemType Directory -Path "$app/src/debug/kotlin/uniffi/windows_compat"
Copy-Item -LiteralPath $source[0].FullName -Destination $dest
Copy-Item "$lab/kotlin/*" "$app/src/debug/kotlin" -Recurse -Force
Copy-Item "$lab/test/*" "$app/src/testDebug/kotlin" -Recurse -Force
Copy-Item -LiteralPath $jna -Destination "$app/jna.aar"
Add-Content "$app/build.gradle.kts" 'dependencies { debugImplementation(files("jna.aar")) }'
Set-Location android
.\gradlew.bat --offline --dependency-verification strict :app:testDebugUnitTest --tests org.ts6mobile.app.LabAdmissionTest
Pop-Location
```

The tests use generated records and a fake `AttemptInterface`. They neither
load the native library nor connect. Keep the generated source, binaries and
staged AAR local and discard the disposable copy after the test.

## Paired chat JVM check

Use the same verified JNA AAR and a second clean export of the reviewed
paired chat revision. In the export step above, replace the ordinary host
commit with `HEAD` from the checkout containing this guide. Use the paired
Rust generator, Android host, adapter and tests from that one commit.
Run `python -IB bindings/android/generate_lab.py --paired-chat` in that export.
Use the generated `windows_compat.kt` from the printed
`.audit/paired-chat-binding-*` directory. The paired generator checks the
x86_64 debug library and Kotlin digest separately.

For this variant copy only `LabChannelChat.kt` from the ordinary lab sources
and `LabChannelChatTest.kt` from the ordinary tests, preserving their package
paths. Add the contents of `$lab/paired-chat/kotlin` to the debug Kotlin source
directory and `$lab/paired-chat/test` to the debug unit test directory. Use
the generated Kotlin and JNA steps above and run `:app:testDebugUnitTest`
without a test filter. No server, device or native library loading is needed.
