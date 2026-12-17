# Muted admission lab

Use one retained `SerializedAdmission(LabAdmission(recordForAttempt))` per lab
session host. The supplier transfers a fresh, owned byte array for each explicit
open that reaches the worker. It can return null when no record is available.
The adapter wipes that array after the binding call. The only projected view is
the initial roster with confirmed mute and local placement.

## Stage the synthetic JVM test

Start with a disposable copy of `android` and the SDK, Gradle distribution and
cached dependencies from the [Android preview setup](../../../android/README.md).

1. In the copy, stage `SerializedAdmission.kt` and `NativeSession.kt` from
   `5dbe70d` and `MutedRoster.kt` from `f517af7` at their debug source paths.
   Also use `NativeSessionTest.kt` from `5dbe70d` at its test source path.
   Gradle compiles that test against the pinned close interface before filtering.
2. Copy this lab's `kotlin/` and `test/` contents into `app/src/debug/kotlin/`
   and `app/src/testDebug/kotlin/` respectively.
3. Copy the locally verified `windows_compat.kt` into
   `app/src/debug/kotlin/uniffi/windows_compat/`.
4. Verify the JNA 5.17.0 AAR against the SHA-256 in the
   [Android binding README](../README.md). Copy it to `app/jna.aar` and add
   `debugImplementation(files("jna.aar"))` to the disposable app's dependencies.
5. Run this command from the disposable Android root.

```powershell
.\gradlew.bat --offline --dependency-verification strict :app:testDebugUnitTest --tests org.ts6mobile.app.LabAdmissionTest
```

The tests use generated records and a fake `AttemptInterface`. They never load
the Rust library or open a session. Keep the generated source and staged AAR
local and discard the disposable copy when finished.
