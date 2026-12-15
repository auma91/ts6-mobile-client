# Windows to Mac handoff

**Android preview only.** Keep [the Windows milestone](https://github.com/auma91/ts6-mobile-client/issues/2) open. This [preview handoff](https://github.com/auma91/ts6-mobile-client/issues/21) leaves the signed candidate and device gates open. The Compose preview uses an in-memory demo adapter. The Rust engine, generated binding experiment and preview have separate entry points. No stock peer or live server result has been recorded. Do not ship the debug APK.

## Reviewed Windows engine

Use [449ecfbdb3eeceb5b32301fcaeab5be62c9109e1](https://github.com/auma91/ts6-mobile-client/commit/449ecfbdb3eeceb5b32301fcaeab5be62c9109e1) on [codex/windows-integration](https://github.com/auma91/ts6-mobile-client/tree/codex/windows-integration) for the Rust replay. [Repository setup](https://github.com/auma91/ts6-mobile-client/actions/runs/49570087997), [offline interoperability](https://github.com/auma91/ts6-mobile-client/actions/runs/49570088497) and [Android preview](https://github.com/auma91/ts6-mobile-client/actions/runs/49570088183) passed on this revision.

The coordinator verified 390 workspace tests in each of debug and release using locked, offline Cargo commands with all features enabled. Strict Clippy and Rustdoc, contracts, the Windows release build, both Android Rust targets and 51 Python QA tests also passed. All nine Rust binding chat tests passed in each of 30 release runs.

Chat is opt-in on the Rust `Session` via `enable_chat`. Read `chat_view` for chat-only updates, which leave the control cursor unchanged and do not wake batch waits. Reconnect requires a fresh scope and membership before sending. Old feeds and drafts are rejected. An exact late echo can match a send marked uncertain after timeout, even after receipt release. The Rust path never resends automatically. Acknowledgements and echoes give no proof of recipient delivery. [Earlier chat review](https://github.com/auma91/ts6-mobile-client/issues/12#issuecomment-7739031193).

The split-frame clock preserves the first sample timestamp across callback fragments. Chat, voice and interoperability replay evidence uses synthetic peers or fixtures. [Earlier split-frame clock review](https://github.com/auma91/ts6-mobile-client/issues/6#issuecomment-7738498889).

### Earlier Windows engine evidence

The earlier implementation at [`73dbce9`](https://github.com/auma91/ts6-mobile-client/commit/73dbce97096833c27d8f3618b53d9ad404589dec) is on [`codex/windows-integration`](https://github.com/auma91/ts6-mobile-client/tree/codex/windows-integration). [Repository setup](https://github.com/auma91/ts6-mobile-client/actions/runs/49555362394), [offline interoperability](https://github.com/auma91/ts6-mobile-client/actions/runs/49555362255) and [Android preview](https://github.com/auma91/ts6-mobile-client/actions/runs/49555362409) passed on that revision.

- **Session.** Reviewed changes revoke old-room capture, retire transports after key failure, bound cancellation and support direct entry and profile recovery. [Session tests](https://github.com/auma91/ts6-mobile-client/issues/10#issuecomment-7736630337) use synthetic peers. [Chat](https://github.com/auma91/ts6-mobile-client/issues/12#issuecomment-7736938878) exchanges private text between two Rust sessions. Releasing a receipt preserves accepted text for a matching echo. Acknowledgement alone cannot establish delivery.
- **Voice.** [The activation tests](https://github.com/auma91/ts6-mobile-client/issues/6#issuecomment-7737188383) cover 24 cases including fractional callbacks and send deadlines. The [Windows libopus 1.6.1 verifier](../experiments/opus/README.md) passed three tests. Two Rust sessions sent 1,000 frames each at 32 kbit/s over local UDP. Each datagram matched the peer's bytes before decoding. Tones, setup and timing were synthetic. This leaves TeamSpeak framing, speech quality and device latency open.
- **Rust checks.** All 374 workspace tests passed in each profile, along with formatting, strict Clippy, Rustdoc, contracts and Windows release compilation. Both Android Rust targets built with `ts6-bindings/native-audio`. The two QA suites passed 51 tests. Sample and replay covered 21 TS3 and 27 TS6 checkpoints per run. All four live cells remain unverified.
- **Binding experiment.** The [JVM run](../bindings/probe/README.md) delivered 10,000 ordered changes in 625 batches, recovered at revision 10101, cancelled 100 operations and closed twice with zero remaining handles or continuations. Generated Kotlin emitted unused-expression warnings. The [Android fixture](../bindings/android/README.md) passed packaging checks for ARM64 and x86_64 and three runs on a disposable API 37 x86_64 emulator. The fixture is separate from the Compose demo.

Use Git blob SHA-256 for the lockfiles. The APK hash identifies only the locally tested debug fixture.

```text
86875d791350dffdf3f954b3dbea3e59f9f8491df8e38eb2c3f2eb21bcb8296d  Cargo.lock
74699269b142b60187b940693628cf32dca02ba801d0b2ae4c39942e111ba100  experiments/opus/Cargo.lock
ac4c5110da505b7cba9b2bae39b6003fec75605e8296b07b68ba620fbbb884a3  probe-debug.apk
```

## Reproduce the engine and room-change regression

The earlier [additional binding test](https://github.com/auma91/ts6-mobile-client/commit/f3f0c0f02c5f2d705f7fc899e6b28d10ae4da48a) brought the total to 375 tests in each profile. It runs activation alongside playback, changes rooms with queued and partial audio, checks for old-room leakage and verifies fresh playback. Only the test file differs from the earlier implementation at `73dbce9`. The Android demo and the binding fixture have separate build instructions.

Use a fresh trusted clone. Start with [Mac setup](macos-setup.md) and [model routing](pstack-routing.md). Keep this handoff open separately. The replay revision below includes the room-change regression.

```sh
set -eu
git fetch origin codex/windows-integration
revision=449ecfbdb3eeceb5b32301fcaeab5be62c9109e1
git merge-base --is-ancestor "$revision" origin/codex/windows-integration
git switch --detach "$revision"
test -z "$(git status --porcelain)"
python3 -B scripts/check_repository.py
cargo fetch --locked
cargo fmt --all -- --check
cargo test --workspace --all-features --locked --offline
cargo test --workspace --all-features --release --locked --offline
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --locked --offline --no-deps
python3 -B scripts/check_contract.py
python3 -B -m unittest discover -s qa/tests
python3 -B qa/coverage/inventory.py
python3 -B -m unittest discover -s qa/coverage
for profile in ts3 ts6
do
    python3 -B qa/interop.py replay "$profile" | python3 -B qa/interop.py compare
done
```

Use JDK 21 and Kotlin 2.4.0 for the additional JVM check. Confirm the compiler version with `kotlinc -version` before running this block. Run it as a shell script so a missing compiler stops the check.

```sh
set -eu
kotlinc_path=$(command -v kotlinc)
test -x "$kotlinc_path"
python3 -B scripts/check_contract.py --kotlinc "$kotlinc_path"
```

Verify that the Kotlin reader runs and rejects all 21 corrupted traces. Compare the [fixture inputs](../fixtures/session.sha256) and the digests below. Follow the [fixture recipe](../fixtures/README.md) for bytecode validation. Synthetic replay does not establish server compatibility.

## Original Android preview evidence

The implementation at [`14166d2`](https://github.com/auma91/ts6-mobile-client/commit/14166d2aae73f43bd639acfc13d8bac3e95a2f80) is on [`codex/windows-integration`](https://github.com/auma91/ts6-mobile-client/tree/codex/windows-integration). [Repository setup](https://github.com/auma91/ts6-mobile-client/actions/runs/49515156792), [offline interoperability](https://github.com/auma91/ts6-mobile-client/actions/runs/49515156880) and [Android preview](https://github.com/auma91/ts6-mobile-client/actions/runs/49515156884) passed on that revision.

The rest of this section records that earlier revision. To reproduce its results, use `revision=14166d2aae73f43bd639acfc13d8bac3e95a2f80` in the checkout above. Its debug APKs and root lockfile hash belong to that build. The current branch includes [later Android search changes](https://github.com/auma91/ts6-mobile-client/commit/5b805e634d280678e3e9e16abcd60033a3bd311a). Repeat device testing on the intended candidate.

The portable Rust workspace and demo were tested separately. A fresh Windows clone from GitHub at the implementation SHA passed the repository check and matched all six contract digests. Both synthetic profiles reported zero mismatches. The implementation and fresh clone were clean afterward. See [the active project](https://github.com/users/auma91/projects/4/views/1) for issue status.

| Surface | Passed | Limits |
| --- | --- | --- |
| Contracts | [#31](https://github.com/auma91/ts6-mobile-client/pull/31) and [the shared vectors](../fixtures/README.md). Six versions, 241 steps twice, 21 corrupt traces rejected by the JVM reader | Keep old vectors intact. Compare every digest before Apple work |
| Rust | 312 all-feature workspace tests in each profile, format, Clippy, Rustdoc, 109 Python tests and both Android Rust targets | Cross-compilation gives no device or native lifecycle result |
| [Bindings](https://github.com/auma91/ts6-mobile-client/issues/5#issuecomment-7728729498) | Kotlin UniFFI 0.30.0 experiment. 10,000 ordered changes, 625 batches, resync, 100 cancellations, closure and three emulator runs | Follow [JVM generation](../bindings/probe/README.md) and [ABI generation](../bindings/android/README.md). Separate probe, no Swift proof |
| [Audio](https://github.com/auma91/ts6-mobile-client/pull/42) | Synthetic 10,000-tick duplex replay, Rust [allocation checks](../experiments/allocations/README.md) and [Windows codec experiment](../experiments/opus/README.md) | Host timing and synthetic loss cannot establish intelligibility or device latency |
| Session | [#46](https://github.com/auma91/ts6-mobile-client/pull/46), [#51](https://github.com/auma91/ts6-mobile-client/pull/51), [#54](https://github.com/auma91/ts6-mobile-client/pull/54) and [#55](https://github.com/auma91/ts6-mobile-client/pull/55). Offline opening, channel view, member actions, scoped file consent and 500-room, 1,000-member recovery | No live sessions or system file operations |
| Storage | [#43](https://github.com/auma91/ts6-mobile-client/pull/43) exercised synthetic identity and trust. [#52](https://github.com/auma91/ts6-mobile-client/pull/52) exercised isolated test keys on an emulator | Native durable storage and backup recovery remain open |
| Android | [Debug build instructions](../android/README.md). Strict offline Gradle, lint, 11 JVM tests and 21 instrumented tests per configuration on API 37 x86_64. Light 360 x 720, dark 1200 x 840 and dark 320 x 640 at 200% text | No physical device or live connection. Emulator graphics buffer warnings and an ADB diagnostic occurred during testing. No spoken TalkBack sign-off |

### Tested environment

Windows x86_64, Git 2.52.0.windows.1, GitHub CLI 2.107.0, Rust and Cargo 1.100.1, Python 3.14.2, Node 24.13.0, JDK 21.0.9, Kotlin CLI 2.4.0, Android Studio D8 9.6.0-alpha09 for the standalone fixture only, and Gradle 9.9.4. The [binding experiment](../bindings/android/README.md) pins SDK 37, Build Tools 36.0.0 and NDK 30.0.16248370. Codex CLI 0.177.4, Bun 1.4.5 and PStack 0.9.188 with 13 selected entry points. Use the [project skills at the implementation revision](https://github.com/auma91/ts6-mobile-client/tree/14166d2aae73f43bd639acfc13d8bac3e95a2f80/.agents/skills). Repeat host trust and routing checks on Mac. Do not copy local runtime state.

### Artifact and fixture checksums

Use SHA-256 over Git blobs for the files below. The debug hashes identify the exact Windows APKs tested locally. [The tested Android source](https://github.com/auma91/ts6-mobile-client/tree/a28c94c8f84e7064cd969c34eaee325934b75dad/android) matches the implementation subtree. A new debug signature or toolchain can change the package hash. Keep generated files out of Git.

```text
0ff7eaafda1aa21cf9ea828c13a5e58f02d4c18fbe3c4caa03a2ca7791a1544d  app-debug.apk
a7e996a22203d30f7c9a420c55baff1dcf39c16f32b691293861e757ea50dd0d  fixture reader classes.dex
5a0bbb1862cb372e53ce7cbc16676ba8abaa3c3e1f0412acd75157950a35bc0a  feature-debug-androidTest.apk
7fc2500249b56a6519ca02bf9630cbdb57351b011c285017d8a771f59b661241  Cargo.lock
19e299723db7658792bc87a6607cda0d8968df91b433d6aac9496c2710f2a420  bindings/probe/Cargo.lock
27290ad7af565505b1d954b40b9bfe593d838d4e7ca05d40a51136f780914cdb  fixtures/session.sha256
e0f42b202edfad614df153dd697e957b67e1a87cb2c15ee5f83066f866fe3b26  qa/fixtures/scenarios.json
af0c05647b87d05be0e5ec169d4d802afbb779b19a51947a12a4c99b078a8ce4  qa/fixtures/sample-observations.json
de68d83cb803f9cb5b1fa486ca194dd6289e49d1a3461fa388f25c030c91c821  qa/coverage/inventory.json
daca729dd10c7a2474ba0e8548508986a24ee078e4017719eb4402903cc3647c  android/gradle/verification-metadata.xml
621008afc4f5d59357fcf06ffa644dd5aade5e091bdc363742710445f73cdaf8  android/gradle/wrapper/gradle-wrapper.jar
```

Compare the following replay digests to the output of `scripts/check_contract.py`.

```text
v1 35 steps twice, snapshot SHA-256 aee39e5004b1ff47dd7df377eff556db9f8a57c91ac440215664ca53af68695c
v2 39 steps twice, snapshot SHA-256 f5b9bd4c765b8c38ad028a32fbfb7cbbb77ed1ee6ada422365ffc2856d991631
v3 50 steps twice, snapshot SHA-256 1502ee72f459f0ae2be1e438d11fcbb09a96788ef1055397dbadda0b1099a181
v4 24 steps twice, snapshot SHA-256 2a4c491eb5166124c3def77f6011bcacf890f02abf2d1895980e297bb80be534
v5 52 steps twice, snapshot SHA-256 7164bd37571133256acee11b91cb12b05cda75470f778f5ca374c7b1f21fd1e2
v6 41 steps twice, snapshot SHA-256 d679c2931f346fd9b91090c763c49ae826cbd91ec47bcadbf46314c13fb843b8
```

### Regressions and limits

[#56](https://github.com/auma91/ts6-mobile-client/pull/56) covers partial history, a single read when history is complete, staying unread after leaving and the compact Jump to latest action. The initial late-history test failed on the old preview at the absent divider. The first fix also exposed a large-type positioning assumption. The revised test follows the visible jump action, and the 200% case checks 48 dp controls. A later review found that a room access notice could occupy the jump destination. The regression at 320 x 120 dp verifies that sending stays disabled, the newest message becomes visible and the notice remains reachable. All 63 final instrumentation checks passed.

The visual walkthrough showed the private chat marker, call state, consent sheet and minimized controls. A resize interrupted a demo share as designed, so an earlier script could not tap Stop afterward. A fresh walkthrough tapped Stop before resizing and confirmed the share ended while the call stayed active. The emulator ran without audio. Some disposable emulator files remained in ignored local directories.

The [final #56 checks](https://github.com/auma91/ts6-mobile-client/pull/56#issuecomment-7731048897) used a disposable emulator. The local debug APK passed signature and archive alignment checks. The four graphics libraries had 16 KiB load alignment. Its only requested permission was the app-defined receiver permission. Backup and cleartext were disabled, with ten packaged backup and device-transfer exclusions. The app cannot provide network, microphone, camera or real screen-sharing evidence. Check again after replacing the adapter and before requesting any release signature.

## Blocked and untested Windows work

- [Connection and server identity](https://github.com/auma91/ts6-mobile-client/issues/10#issuecomment-7728386226) need a documented, permitted route for truthful client identification. Follow the [adapter assessment](adapter-assessment.md). Keep server trust approval before sensitive operations. The offline opening exchange stops before identity use. Do not reuse another client's version material.
- [Stock comparison](https://github.com/auma91/ts6-mobile-client/issues/9) has a [71-operation plan](../qa/coverage/README.md) and four untested combinations. Cover self-hosted and commercially hosted TS3 and TS6 servers. Record exact official builds, endpoint roles, server configuration, negative controls and observed outcomes. Login, populated channels, chat in both directions, reconnect and duplex voice all require live evidence. Never put server settings, captures or private data in a worker checkout or report.
- [Voice activation](https://github.com/auma91/ts6-mobile-client/commit/bb68f3cce88270572ceb4b89a9e16c8e3265b904) and [chat](https://github.com/auma91/ts6-mobile-client/commit/5d71d981ca60b4d7f8a95115613d1e63cb7d267d) passed independent rechecks on the linked revisions. The original drafts and local branches remain separate. Test both features through the authorized adapter with a stock peer before claiming compatibility.
- [Storage](https://github.com/auma91/ts6-mobile-client/issues/11) requires native persistence and deletion, lock and recovery tests, backup exclusion, export and platform security validation. Synthetic store and Keystore tests cannot prove hardware backing or safe restoration.
- [Hardware voice](https://github.com/auma91/ts6-mobile-client/issues/13) requires physical Android hardware, Bluetooth and other routes, interruptions, real speech and measured latency. [Media qualification](https://github.com/auma91/ts6-mobile-client/issues/14) needs the live path, authorized endpoints and cleared rights before sharing or viewing can qualify. Keep capabilities separate for each server and build.
- [Native integration](https://github.com/auma91/ts6-mobile-client/issues/15) depends on the core workflows, Android UI and hardware voice. Track [Android polish](https://github.com/auma91/ts6-mobile-client/issues/7), [media](https://github.com/auma91/ts6-mobile-client/issues/16), [advanced workflows](https://github.com/auma91/ts6-mobile-client/issues/17), [messaging](https://github.com/auma91/ts6-mobile-client/issues/18) and [release qualification](https://github.com/auma91/ts6-mobile-client/issues/19). Spoken accessibility, physical input and performance, rights and notices, signed APK and AAB, clean upgrade and rollback remain open.

## Ordered Mac work

1. In [Session 4](sessions.md), verify the tool and hook inventory, trusted project, worker isolation, model and effort. Repeat the scoped probe and replay on a clean checkout before [accepting the core](https://github.com/auma91/ts6-mobile-client/issues/22). Maintain one independent Sol High reviewer per change and protected CI.
2. Establish [Swift binding and Keychain proof](https://github.com/auma91/ts6-mobile-client/issues/24). Reuse the same contracts and compare ordering, cancellation, resync, closure, ownership and memory. Verify key access on device.
3. Build [iPhone and iPad flows](https://github.com/auma91/ts6-mobile-client/issues/25) against [the approved design](../DESIGN.md). Validate [native audio](https://github.com/auma91/ts6-mobile-client/issues/26) on devices and keep [media](https://github.com/auma91/ts6-mobile-client/issues/27) dependent on positive evidence.
4. Run [integration and polish](https://github.com/auma91/ts6-mobile-client/issues/28), including GStack device QA, design review and cleanup on the Mac. Reconcile both platforms against [the matrix](compatibility.md) and [release gates](verification.md). [Publication](https://github.com/auma91/ts6-mobile-client/issues/29) requires a separate owner decision.
