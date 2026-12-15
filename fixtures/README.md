# Offline session contracts

Run these commands at the repository root with Python 3.11+ and stable Rust.

```sh
python scripts/check_contract.py
cargo test --locked --offline -p ts6-session --features fixtures --test ports
```

Pass `--kotlinc <path-to-kotlinc>` to the Python command for the JVM comparison. On Windows, Android Studio may include `plugins/Kotlin/kotlinc/bin/kotlinc.bat`. Put Java on PATH. Kotlin compares all six Rust traces against the expected values and checks privacy invariants and contiguous revisions. The JVM check rejects corrupted traces that alter acknowledgements, deadlines, revision order, capability evidence, move reasons, retry conditions or broadcast outcomes. It also rejects changes that drop recovered outcomes or reopen capture after resync. Android ABI and generated binding checks run separately.

The [SHA-256 manifest](session.sha256) covers the UTF-8 input files including headers and final LF. Normalize CRLF to LF before hashing for older Windows checkouts. The Python check runs the locked offline Rust suite with all features, compares each version's two emitted traces against the expected columns and prints a digest for one pass. For each snapshot hash concatenate all columns after the first four, separated by tabs, with one LF per row and no header. Keep old vectors intact when introducing a new version.

### Optional Android bytecode check

Use the installed [Kotlin-compatible D8](https://developer.android.com/build/kotlin-support) and platform JAR. This Windows example compiles the same JVM reader to DEX and checks the checksum and entry point. It uses API 26 as a compiler test input only. Device support, binding generation, runtime loading and signing require separate verification.

```powershell
$studio = "C:\Program Files\Android\Android Studio"
$sdk = "$env:USERPROFILE\AppData\Local\Android\Sdk"
python scripts/check_contract.py --kotlinc "$studio\plugins\Kotlin\kotlinc\bin\kotlinc.bat" `
    --dex "$studio\plugins\android\lib\r8.jar" "$sdk\platforms\android-37.0\android.jar" "$sdk\build-tools\36.0.0\dexdump.exe"
```

Treat compiler diagnostics as a failed check even if a DEX file exists. On the Windows test host, Build Tools 36.0.0 bundled D8 8.10.9-dev, which reported unsupported Kotlin 2.4 metadata. Android Studio's D8 9.6.0-alpha09 passed the fixture check. The experiment does not select an alpha dependency for the application.

### Native Android replay on Windows

Use the SDK path above and a disposable emulator containing only synthetic data. Install both Rust targets with `rustup target add aarch64-linux-android x86_64-linux-android`. The Windows experiment used NDK r30 and API 26 as the linker input.

```powershell
$llvm = "$sdk\ndk\30.0.16248370\toolchains\llvm\prebuilt\windows-x86_64\bin"
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$llvm\aarch64-linux-android26-clang.cmd"
$env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER = "$llvm\x86_64-linux-android26-clang.cmd"
cargo test --workspace --all-features --release --locked --offline --no-run `
    --target aarch64-linux-android --target x86_64-linux-android
```

The optional Python check deletes its temporary output. To retain a reader for Android Runtime (ART), rebuild with the same inputs and compare the SHA-256 printed by both commands.

```powershell
$out = New-Item -ItemType Directory -Path "target/reader-$([guid]::NewGuid().ToString('N'))"
& "$studio\plugins\Kotlin\kotlinc\bin\kotlinc.bat" fixtures/ContractReader.kt -Werror -include-runtime -d "$out\reader.jar"
if ($LASTEXITCODE -ne 0) { throw "Kotlin compilation failed" }
$diagnostics = & java -cp "$studio\plugins\android\lib\r8.jar" com.android.tools.r8.D8 --release --min-api 26 `
    --lib "$sdk\platforms\android-37.0\android.jar" --output "$out" "$out\reader.jar" 2>&1
if ($LASTEXITCODE -ne 0 -or $diagnostics) { throw "D8 failed or emitted diagnostics $diagnostics" }
& "$sdk\build-tools\36.0.0\dexdump.exe" -c "$out\classes.dex"
if ($LASTEXITCODE -ne 0) { throw "DEX validation failed" }
Get-FileHash "$out\classes.dex" | Format-List
```

1. Select the test emulator explicitly using `adb -s <emulator>` for each operation. Check `shell getprop ro.product.cpu.abilist` and `shell getprop ro.dalvik.vm.native.bridge`. Record translation separately from native hardware.
2. For each supported ABI, push only the just-built test executables printed by Cargo into a fresh directory under `/data/local/tmp`. Set their mode to 555. Run each with `--test-threads=1 --show-output`. Require exit zero for the unit, replay and port suites.
3. Compare the lines beginning with `TS6` and a tab against the Windows output of `cargo test --workspace --all-features --locked --offline -- --show-output`. Compare in order **within each version** since Cargo may run the binaries in different orders. Require 70 v1, 78 v2, 100 v3, 48 v4, 104 v5 and 82 v6 rows, including both passes.
4. To test ART, retain the DEX from the reader build, put it at the test root with mode 444 and place all six TSVs under `fixtures/`. From that root feed the Android rows without their leading `TS6` field and tab into `CLASSPATH=classes.dex dalvikvm ContractReaderKt`. Require all six versions to pass. Run one negative replay with the first `uncertain` outcome replaced by `accepted` and another with the first `+:2,+:3` capability field replaced by `+:1,+:3`. Require a nonzero exit with a snapshot mismatch for each. Discard the test emulator state.

This tests the native Rust executables and the separate Kotlin reader. Generated bindings, app packaging, user interface, devices and live interoperability have their own gates.

## Version 1

Run `cargo test --workspace --locked` from the repository root. The Rust test queues synthetic inputs through a mock transport and compares every public field after each step. Replay the same UTF-8 TSV vectors from Kotlin and later Swift. No password, live host, credentials or third-party code required.

Each row in [session-v1.tsv](session-v1.tsv) starts with the event epoch, action and two integer arguments. Remaining columns are the expected snapshot. The first line names columns. Zero denotes absent identifiers or false flags. A numeric share state is a pending consent request. Only `live` represents a confirmed broadcast. Revisions advance once per observable state change.

- `ready` and `forced` take the confirmed channel in A. Only Ready with a newer epoch can establish a session.
- `move` takes a request ID and destination. `result` returns its ID and success flag. `capability` takes a sharing availability flag.
- `choose` takes a fresh ID. `broadcast` reports its ID and successful negotiation flag. Moves and share requests share an increasing ID sequence per epoch.
- `open` is a permission-checked local intent. `mute` closes only the mic. `stop` ends or cancels sharing. `interrupt` closes both gates. `lost` ends the session.

This initial contract models state transitions. It cannot acquire a microphone, capture a screen, negotiate a stream or contact a server. Native I/O, queue disposal, network interoperability and the rest of the application contracts need their own tests.

## Connection scope in fixtures v2–v6

Use `Context::new(server, identity, epoch)` to describe a synchronized candidate. After each successful `Control::ready` or `reconnect`, copy `control.snapshot().context`. The session assigns a fresh private instance even if the input came from an earlier snapshot. Reconnect still requires the same server and identity and a newer epoch than every admitted attempt.

Bind commands, transport observations, tree updates and device callbacks to their original context when creating the work. Keep that context with queued work through delivery. Looking up the latest context when a callback fires can attach an old ACK to a new request. Correlate by full context and request ID. Use the original receipt identity to acknowledge outcomes retained across reconnect.

If key unlock or instance allocation fails, the transport receives the unbound candidate for cleanup. Reconnect checks the phase, server, identity and epoch before touching the transport. Loss or close of an active connection disconnects the admitted context.

The instance is local to the running process. Never persist or reconstruct it. A checked counter issues instances without retaining connection history and returns `Busy` on exhaustion. The synthetic replay maps each fixture epoch to its issued context within that run. TSV rows, schema numbers and snapshot digests exclude the process-local instance.

## Version 2

[Session v2](session-v2.tsv) exercises the [control boundary](../crates/session/src/control.rs) starting at synchronized placement. The first four fields are input epoch, action, A and B. Server reference 60 and identity reference 90 stay constant. IDs are positive unsigned integers. A ready event after loss must increase the epoch and retain the same server and identity. Late events carry their original epoch. The adapter supplies strictly increasing event sequence numbers per epoch, including for rejected results. The duplicate tree input reuses the preceding sequence.

| Action | A | B |
| --- | --- | --- |
| ready | Confirmed channel | Unused |
| tree, duplicate_tree | Use the three synthetic rooms in the first tree row | Unused |
| permissions | Current channel | 0 denies talk and broadcast, 1 allows talk with unsupported broadcast, 2 allows both |
| allow | Local microphone permission flag | Unused |
| press, release, choose | Request ID | Unused |
| move, send, transfer | Request ID, also the synthetic draft or file handle where applicable | Channel ID |
| abort | New request ID | Transfer request ID |
| ack, broadcast | Original request ID | Success flag. Broadcast requires consent and negotiated startup |
| tick | Elapsed milliseconds | Unused |
| interrupt, lost, close | Unused | Unused |

Read the remaining fields as the immediate error and the resulting projection. Error zero means no immediate error. Stable codes 1–13 are defined by `control::Error`. Only Busy and NotReady are retryable. Each admitted write starts pending. A receipt records `epoch:request:channel:outcome`. An acknowledgement confirms the operation at the adapter boundary. Recipient delivery requires separate evidence.

The v2 reader preserves the original serialized projection. Each synthetic press or picker action uses the capture generation at that row. Real callers must take `view.capture_generation` when the user acts and keep it with the command, even if submission is delayed. Refreshing the token at submission would allow a stale gesture to restart capture after an interruption or room change.

For moves the positive v2 fixture result represents both the acknowledgement and confirmed placement in one update. When delivered separately, both must arrive before acceptance. A fresh `MoveConfirmed` can publish a placement delta even when it returns `WrongTarget` for an unmatched acknowledgement. Any pending move with a different request ID reconciles against the reported room under the ordinary placement rules. A same-room placement leaves capture and permissions intact. A contradictory target for the matching pending move or a move timeout requires resynchronization.

Messages and transfers have independent five-second synthetic deadlines. A missing acknowledgement yields `Uncertain` and frees the queue slot. A transfer canceled by local lifecycle cleanup before its deadline, including on link loss, yields `Aborted`. `Aborted` describes local cleanup. Server completion and rollback remain unverified. Any retry requires a new explicit request.

The three visible receipts show the latest operation of each kind. After resync, read `terminal_receipts(snapshot.cursor())` to recover earlier outcomes too. The single consumer copies these results and calls `acknowledge_receipt(receipt.identity())` only after handling each outcome. Identity includes the original context and request ID. New writes reserve space within a 64-receipt bound. Exhaustion returns Busy while safety controls remain available.

The tree field holds comma-separated `channel:parent:locked:visible` entries. Parent zero denotes a root. Hidden occupancy uses `?`. The two permission characters describe talk and broadcast in order. `?` means unknown, `+` available, `!` denied and `x` unsupported. The three audio digits indicate OS permission, open microphone and deafen. Share uses the v1 encoding. A dash denotes an absent tree or receipt.

The synchronous owner returns a cursor containing schema, the full issued context and revision. Each ordered change replaces the fixed-size control view and tree revision. Read tree rows at the matching current cursor. If the cursor is stale, reload the snapshot. The history holds 64 changes with a tested 32 KiB payload ceiling. A zero limit, gap, wrong scope, schema mismatch or expired cursor requires a new snapshot. A consumer that cancels its wait must discard its cursor and resnapshot. Async cancellation, binding lifetime and pacing still require the binding experiment.

The [mock ports](../crates/session/src/ports.rs) compile only for unit tests or with the `fixtures` feature. The external [port test](../crates/session/tests/ports.rs) shows how to supply a fake monotonic clock, deterministic IDs, scoped key lookup, bounded transport and synthetic audio source. Use default features for production. The ports carry opaque references and synthetic samples only. No live grants, private content or recorded media are part of these checks. If key unlock fails at the synchronization barrier, the session disconnects the candidate context and returns the key error. Reconnect checks phase and context before admitting a candidate.

## Version 3

[Session v3](session-v3.tsv) extends the replay format with audio probes and a list of the deltas emitted by each input. It preserves the control schema 2 projection. Each `elapse` advances the fake clock without running a scheduled tick. The next ordered adapter input first checks context and sequence, then handles due writes in deadline order before applying the input. A placement change invalidates the active audio registration and purges its queue before deadline retirement can call transport. At a tied deadline, message, transfer and move expire in that order. Move expiry enters reconnecting with the outcome uncertain and terminates any remaining writes for the lost connection. A valid input may return an error after publishing expiration deltas.

In v3 a `press` that opens capture saves the device registration token under its epoch and request ID. A successful `press` while capture is open leaves the existing registration in place. For `sample` and `take`, the first column is the registration's original epoch and A is the request ID that opened capture. `sample` submits the synthetic sample in B and reports `queued` or `dropped`. `take` reports the sample or `empty`. `forced` reports authoritative placement in channel A. All other actions follow v2. The audio probe field is `-` when no sample operation is requested.

The last column holds deltas separated by `|`, a dash for no change, or `resync` for a new epoch. Each delta lists revision, phase, channel, tree revision, permissions, audio, share, movement, message and transfer, separated by `~`. Rust fetches one change per batch. Both readers verify every intermediate view, the revision sequence, the final projection and the error for each input.

Every start receives a fresh device token. Bind it to the callback at registration, reject samples with outdated tokens before enqueue and check the frame's token against `can_transmit_audio` immediately before sending. Gate closure invalidates the token synchronously and purges queued audio. Rust regression tests exercise repeated presses and request ID reuse after reconnect through the same replay logic. A separate test covers a port that queues a sample before returning a start error. A later attempt requires a fresh user action. Native audio I/O and transport require their own conformance tests.

## Version 4

[Session v4](session-v4.tsv) exercises control schema 3. Commands carrying an older control schema return `Schema` and old cursors require a resnapshot. Versions 2 and 3 replay the same typed inputs through their original two-character permission projection. Version 1 retains its own schema 1.

The permissions field contains the talk and broadcast capabilities in that order, separated by a comma. `?` is unknown. `+:evidence` is available, `!:reason:evidence` is denied and `x:reason:evidence` is unsupported. Snapshots and deltas use the same encoding. Each reason family uses its own numeric codes.

| Code family | 1 | 2 | 3 |
| --- | --- | --- | --- |
| Denial reason | Insufficient talk power | Missing permission | — |
| Unsupported reason | Server feature unavailable | Incompatible codec | — |
| Evidence source | Synthetic | Server permissions | Negotiation |

The `capabilities` action takes the current channel in A and a scenario in B. Every scenario is synthetic. The source codes exercise the projection of server permission and negotiation evidence in the mock.

| Scenario | Talk | Broadcast |
| --- | --- | --- |
| 0 | `!:1:2` | `x:1:3` |
| 1 | `+:1` | `+:3` |
| 2 | `+:2` | `+:3` |
| 3 | `!:1:2` | `!:2:2` |
| 4 | `!:2:2` | `!:2:2` |

Changing only evidence or a reason publishes a delta and preserves capture authorization. An identical update leaves the revision unchanged. Revoking availability closes the affected gate and purges microphone samples when talk is revoked. Placement changes, disconnect and close reset both feature capabilities to unknown. Once reconnect admits a candidate for key unlock, that epoch is spent even if unlock fails. Unlock failure disconnects that candidate and preserves the published context and revision. Later attempts must use a higher epoch.

## Version 5

[Session v5](session-v5.tsv) exercises control schema 4. A move denial includes the original receipt identity and target. The adapter emits `MoveDenied` with a reason it can establish for that request. A legacy negative `Ack` retains the generic `Denied` outcome. A contradictory acknowledgement or placement still requires resynchronization.

| Move denial code | Reason | Retry code | Condition for a new user request |
| --- | --- | --- | --- |
| 1 | Channel full | 1 | Space is available |
| 2 | Password required | 2 | Supply a password |
| 3 | Password rejected | 2 | Supply a corrected password |
| 4 | Missing permission | 3 | Authorization has changed |
| 5 | Unspecified | 4 | No retry guidance is available |

The engine never retries a move automatically. Denials carry only stable codes and opaque IDs. The broadcast result codes are 1 for started after consent and negotiated startup, 2 for picker canceled, 3 for failed and 4 for unconfirmed on a legacy negative callback. Only a matching confirmed start opens sharing. Lifecycle and privacy actions can close it before a callback, after which that callback is rejected.

Each delta and snapshot contains the latest movement receipt and the latest reported broadcast result. The latter remains available until another broadcast result replaces it, even across reconnect. Use the full original context and request ID to correlate it with the intent. Use the current share state to render capture activity. After `Resync`, fetch the current snapshot and call `terminal_receipts(snapshot.cursor())` to recover earlier unacknowledged move outcomes. Handle and acknowledge them by original identity. If the cursor has advanced, fetch a fresh snapshot before reading the list. The bounds remain 64 changes, 32 KiB of change payloads and 64 write receipts including reserved pending slots.

V5 encodes a typed move denial as `epoch:request:channel:denied:reason:retry` and a broadcast result as `epoch:request:outcome`. It appends the broadcast result to each v4 delta and adds the broadcast result and comma-separated terminal receipts before the snapshot's probe column. The `deny_move` and `broadcast_complete` actions take the request ID and a result code. `duplicate_denial` reuses the last event sequence, `overflow` publishes A safety interruptions before the next read and `ack_receipt` acknowledges a receipt in its original epoch. The vectors cover late and stale callbacks, overflow, reconnect and capture staying closed during recovery.

## Version 6

[Session v6](session-v6.tsv) exercises control schema 5. An admitted `ChooseSource` reserves a slot in the same 64-receipt budget as writes. Admission returns `Busy` when all slots are occupied and requires no transport queue space. Stop, revocation, interruption, disconnect and close remain available at capacity.

Each admitted source choice produces one terminal `Outcome::Broadcast`, with the original `Command`, including its context and request ID. Pending choices invalidated by stop, a room change, revocation, interruption, disconnect or close produce `Interrupted` (5). Stopping a started share leaves its `Started` receipt intact. A callback must match the still-pending choice in the current epoch. Use `view.share` for capture activity and `view.broadcast_result` for the latest choice outcome.

After resync, read `terminal_receipts(snapshot.cursor())` for all unacknowledged write and source-choice outcomes, including earlier epochs. Acknowledge each outcome by original context and request ID. This releases its slot and keeps the latest result visible. A new epoch may reuse a request ID while the earlier receipt is still present. History remains limited to 64 changes and 32 KiB of change payloads.

The TSV retains the v5 columns and adds the `epoch:request:channel:broadcast:outcome` form to the terminal receipt list. `old_schema` submits a source choice with request ID A and schema B. V1–v5 keep their original projections. In particular, v5 shows the latest callback-reported broadcast result and omits source-choice terminal receipts. The Rust and Kotlin v6 replays cover overflow recovery, reconnect, old-epoch callbacks, reusing a request ID and acknowledging receipts independently.
