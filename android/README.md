# Native Android preview

The debug app hosts the [Compose feature](feature/README.md) with local synthetic data. The presentation adapter supplies demonstration state. It has no server, capture or media implementation. The app manifest requests no internet, microphone or camera access. The release variant is disabled until the live session and release checks are ready. A new process resets the demo. Resizing retains the active conversation and cancels unconfirmed share requests.

## Reproduce on Windows

Use a JDK 21 shell with `ANDROID_HOME` pointing at an SDK containing `platforms;android-37.0`, `build-tools;36.0.0` and current platform tools. Start in this directory.

```powershell
(Get-FileHash gradle/wrapper/gradle-wrapper.jar -Algorithm SHA256).Hash
.\gradlew.bat --dependency-verification strict :feature:testDebugUnitTest :app:testDebugUnitTest :feature:assembleDebugAndroidTest :app:assembleDebug :feature:lintDebug :app:lintDebug
```

The first build downloads tools and dependencies. For a cached clean rebuild, add `--offline clean` before the tasks. To run UI tests, use an isolated API 37 emulator with no personal accounts. Set `ANDROID_SERIAL` to its serial. The test package hosts the same composable as the app.

```powershell
adb -s $env:ANDROID_SERIAL install -r app/build/outputs/apk/debug/app-debug.apk
adb -s $env:ANDROID_SERIAL install -r feature/build/outputs/apk/androidTest/debug/feature-debug-androidTest.apk
adb -s $env:ANDROID_SERIAL shell am start -W -n org.ts6mobile.preview/org.ts6mobile.app.MainActivity
adb -s $env:ANDROID_SERIAL shell am instrument -w org.ts6mobile.feature.test/androidx.test.runner.AndroidJUnitRunner
```

Require the runner to report all 26 tests passing (25 UI tests and the Keystore test below). A successful shell exit alone can hide failed assertions. Repeat the UI checks at 360 x 720 dp light, 320 x 640 dp dark with 200% font scale, 1200 x 840 dp dark, and 720 x 360 dp dark with 150% font scale. Repeat the landscape run with animations disabled. Keep the software keyboard enabled. In a focused conversation, check Ctrl+F for search, Escape to close search and Tab or Shift+Tab to leave the draft without editing it. Check the conversation name and matching messages above the landscape keyboard. In split view during a call, check both search panes. Resize across 144 dp of usable height with a result focused. During a minimized share, verify the audio label and the Stop action. Preserve failures and compare the same APK after changes to emulator settings. [Release gates](../docs/verification.md) still apply.

## Synthetic Keystore wrapping (issue #11)

With the feature test APK installed on a disposable Android test device, run this test on its own and require the runner to report one passing test.

```powershell
adb -s $env:ANDROID_SERIAL shell am instrument -w -e class 'org.ts6mobile.feature.AndroidKeystoreWrappingTest#syntheticWrappingChecksScopeAndKeyLifetime' org.ts6mobile.feature.test/androidx.test.runner.AndroidJUnitRunner
```

The test round-trips invented bytes with non-exportable AES-GCM keys, provider-generated IVs and profile- and server-scoped associated data. It checks authentication failure for altered ciphertext, either scope mismatch, a different key and a new key generated after deletion of the original. Fixture aliases are random and scoped to the test, and the test deletes only the keys it creates. [Android Keystore](https://developer.android.com/privacy-and-security/keystore)

Evidence is limited to in-memory synthetic wrapping on the tested device and OS. Device lock, hardware backing, process restart, app backup and restore, and production security remain outside this test. [Android Auto Backup](https://developer.android.com/identity/data/autobackup)

## Retained Android binding (issue #15)

From the repository root, run `python -IB bindings/android/generate_lab.py --retained`. The generator prints the SHA-256 for each ABI and creates one `.audit/retained-binding-<unique>/` containing `windows_compat.kt`, `arm64-v8a/libwindows_compat.so`, and `x86_64/libwindows_compat.so`. Copy the pinned JNA 5.17.0 AAR into that directory as `jna.aar`. Gradle requires exactly those four files and uses the Kotlin and JNA digests pinned by [the generator](../bindings/android/generate_lab.py) and [the Android binding verifier](../bindings/android/verify.py).

From `android/`, substitute the generated directory name and the two corresponding 64-character SHA-256 values printed by the generator. Pass all three properties together. This builds the Debug APK with the verified binding inputs and JNA.

```powershell
.\gradlew.bat --offline --dependency-verification strict `
    '-PretainedBinding=retained-binding-<unique>' `
    '-PretainedArm64Sha256=<arm64-v8a SHA-256>' `
    '-PretainedX86_64Sha256=<x86_64 SHA-256>' `
    :app:assembleDebug
```

## Interactive chat binding for the x86_64 emulator (issues #12 and #15)

Run `python -IB bindings/android/generate_lab.py --interactive-chat` from the repository root.
Keep the printed native SHA-256 and the name of the new directory under `.audit/`.
The generator writes the library beside the Kotlin file. Inside that directory,
create `x86_64/` and move `libwindows_compat.so` into it. Add the same pinned JNA
5.17.0 AAR as `jna.aar`. Leave exactly these three files in the directory.

- `windows_compat.kt`
- `jna.aar`
- `x86_64/libwindows_compat.so`

From `android/`, substitute the generated directory name and native hash together.
Omit the retained binding and lab flags. This debug build stages the binding
without enabling a network manifest or starting a session.

Set `ANDROID_HOME` to the absolute SDK path containing Windows NDK
`30.0.16248370`. Interactive staging uses that NDK's `llvm-readelf.exe` to
check that each external function in the pinned staged Kotlin has a defined,
visible dynamic function export in the staged x86_64 library.

```powershell
.\gradlew.bat --offline --dependency-verification strict `
    '-PinteractiveBinding=interactive-chat-binding-<unique>' `
    '-PinteractiveX86_64Sha256=<x86_64 SHA-256>' `
    :app:testDebugUnitTest :app:assembleDebug
```

## Tool and dependency boundaries

- [Gradle 9.9.4 checksums](https://gradle.org/release-checksums/) cover the wrapper JAR (`621008afc4f5d59357fcf06ffa644dd5aade5e091bdc363742710445f73cdaf8`) and the binary distribution pinned in the wrapper properties. Generated wrapper files are Gradle build tooling under Apache-2.0.
- [Android Gradle plugin 9.5.3](https://developer.android.com/build/releases/agp-9-5-0-release-notes) supplies Android tooling. Compose compiler 2.4.0, Activity Compose 1.13.0 and BOM 2026.09.00 use Maven Central and Google Maven. The 2026.12.00 BOM required compilation against 37.1 in the metadata check. This preview uses 37.0 and provisionally sets minimum API 26. Device support is unverified.
- AndroidX Test and JUnit stay in test configurations. Espresso Core 3.8.0-alpha04 is pinned for the API 37 input manager fix. The previous runner failed before exercising the screens.
- The [SHA-256 inventory](gradle/verification-metadata.xml) covers resolved Windows build inputs. Review new checksums and sources before updating it. Verification on a different build host can require additional platform artifacts. Full transitive source, notice, native code and redistribution clearance remain open. Do not ship the preview.
