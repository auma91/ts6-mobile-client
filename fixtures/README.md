# Offline session contracts

Run these commands at the repository root with Python 3.11+ and stable Rust.

```sh
python scripts/check_contract.py
cargo test --locked --offline -p ts6-session --features fixtures --test ports
```

Pass `--kotlinc <path-to-kotlinc>` to the Python command for the JVM comparison. On Windows, Android Studio may include `plugins/Kotlin/kotlinc/bin/kotlinc.bat`. Put Java on PATH. Kotlin reads both Rust traces, checks the expected values and privacy invariants, then must reject a deliberately corrupted acknowledgement. This exercises the JVM reader separately from the Android ABI and generated bindings.

The [SHA-256 manifest](session.sha256) covers the UTF-8 input files including headers and final LF. Normalize CRLF to LF before hashing for older Windows checkouts. The Python check runs the locked offline Rust suite, compares each version's two emitted traces against the expected columns and prints a digest for one pass. For each snapshot hash concatenate all columns after the first four, separated by tabs, with one LF per row and no header. Keep old vectors intact when introducing a new schema.

### Optional Android bytecode check

Use the installed [Kotlin-compatible D8](https://developer.android.com/build/kotlin-support) and platform JAR. This Windows example compiles the same JVM reader to DEX and checks the checksum and entry point. It uses API 26 as a compiler test input only. Device support, binding generation, runtime loading and signing require separate verification.

```powershell
$studio = "C:\Program Files\Android\Android Studio"
$sdk = "$env:USERPROFILE\AppData\Local\Android\Sdk"
python scripts/check_contract.py --kotlinc "$studio\plugins\Kotlin\kotlinc\bin\kotlinc.bat" `
    --dex "$studio\plugins\android\lib\r8.jar" "$sdk\platforms\android-37.0\android.jar" "$sdk\build-tools\36.0.0\dexdump.exe"
```

Treat compiler diagnostics as a failed check even if a DEX file exists. On the Windows test host, Build Tools 36.0.0 bundled D8 8.10.9-dev, which reported unsupported Kotlin 2.4 metadata. Android Studio's D8 9.6.0-alpha09 passed the fixture check. The experiment does not select an alpha dependency for the application.

## Version 1

Run `cargo test --workspace --locked` from the repository root. The Rust test queues synthetic inputs through a mock transport and compares every public field after each step. Replay the same UTF-8 TSV vectors from Kotlin and later Swift. No password, live host, credentials or third-party code required.

Each row in [session-v1.tsv](session-v1.tsv) starts with the event epoch, action and two integer arguments. Remaining columns are the expected snapshot. The first line names columns. Zero denotes absent identifiers or false flags. A numeric share state is a pending consent request. Only `live` represents a confirmed broadcast. Revisions advance once per observable state change.

- `ready` and `forced` take the confirmed channel in A. Only Ready with a newer epoch can establish a session.
- `move` takes a request ID and destination. `result` returns its ID and success flag. `capability` takes a sharing availability flag.
- `choose` takes a fresh ID. `broadcast` reports its ID and successful negotiation flag. Moves and share requests share an increasing ID sequence per epoch.
- `open` is a permission-checked local intent. `mute` closes only the mic. `stop` ends or cancels sharing. `interrupt` closes both gates. `lost` ends the session.

This initial contract models state transitions. It cannot acquire a microphone, capture a screen, negotiate a stream or contact a server. Native I/O, queue disposal, network interoperability and the rest of the application contracts need their own tests.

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

Read the remaining fields as the immediate error and the resulting projection. Error zero means no immediate error. Stable codes 1–13 are defined by `control::Error`. Only Busy and NotReady are retryable. Each accepted write starts pending. A receipt records `epoch:request:channel:outcome`. An accepted acknowledgement confirms the operation at the adapter boundary. It does not prove recipient delivery. A message timeout or room change cancels queued channel text and leaves the prior destination visible with an uncertain outcome. A move timeout requires resynchronization. The five-second clock threshold is a synthetic contract parameter.

The tree field holds comma-separated `channel:parent:locked:visible` entries. Parent zero denotes a root. Hidden occupancy uses `?`. The two permission characters describe talk and broadcast in order. `?` means unknown, `+` available, `!` denied and `x` unsupported. The three audio digits indicate OS permission, open microphone and deafen. Share uses the v1 encoding. A dash denotes an absent tree or receipt.

The synchronous owner returns a cursor containing schema, server, identity, epoch and revision. Each ordered change replaces the fixed-size control view and tree revision. Read tree rows at the matching current cursor. If the cursor is stale, reload the snapshot. The history holds 64 changes with a tested 32 KiB payload ceiling. A zero limit, gap, wrong scope, schema mismatch or expired cursor requires a new snapshot. A consumer that cancels its wait must discard its cursor and resnapshot. Async cancellation, binding lifetime and pacing still require the binding experiment.

The [mock ports](../crates/session/src/ports.rs) compile only for unit tests or with the `fixtures` feature. The external [port test](../crates/session/tests/ports.rs) shows how to supply a fake monotonic clock, deterministic IDs, scoped key lookup, bounded transport and synthetic audio source. Use default features for production. The ports carry opaque references and synthetic samples only. No live grants, private content or recorded media are part of these checks.
