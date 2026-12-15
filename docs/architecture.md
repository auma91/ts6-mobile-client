# Shared engine and native clients

Product baseline approved December 14, 2026 in the Astra planning session. Independent review of engineering changes remains required. The owner's diagrams 05–06 put a single Rust core behind two native shells. Retain that ownership and direct server path. Split control traffic from real-time data. All signatures below are design sketches.

```mermaid
flowchart TD
  I["Mac phase · SwiftUI / UIKit · iPhone and iPad"] --> B["UniFFI · typed commands and batched changes"]
  A["Windows phase · Kotlin / Compose · Android"] --> B
  B --> C["Rust session · lifecycle, messaging, permission hints, capabilities"]
  C --> D["Rust store · scoped settings, encrypted records and migrations"]
  C --> P["Replaceable protocol adapter · resolver, transport and server state"]
  C --> V["Rust voice · codec, jitter, levels, mixing and transmission policy"]
  V <--> P
  I <--> N["Native adapters · audio device, secure keys, lifecycle, screen and camera"]
  A <--> N
  N <-->|bounded PCM buffers| V
  N <-->|key operations| D
  N <-->|native video surfaces| M["Optional verified TS6 media session"]
  C --> M
  P <--> S["Existing hosted or self-hosted server"]
  M <-.->|only negotiated paths| R["Authorized peers or service"]
```

## ADR 1 · One authoritative session

Considered a thin Rust packet API with native reducers (`Client.poll_packet → KotlinStore / SwiftStore`), and a Rust application session with native view projections (`Session.next_batch → ScreenState`). Both can deliver native interaction and direct connections. The packet API exposes library churn and requires two implementations of reconnect, target routing and permission invalidation. Choose the session. Trade a more deliberate binding contract for one reproducible event history. Native code retains navigation, scrolling, accessibility focus, sheets, composition and transient editing.

- `contract` owns value types and stable error codes. Key entities by trusted server identity, local identity, connection epoch and scoped IDs. Never persist transient client IDs as account keys. A target is server, channel ID or private peer UID, always scoped. Capabilities are unknown, available, denied(reason) or unsupported(reason), with evidence per feature. Recompute after moves and permission changes.
- `session` serializes intents, authoritative events and deadlines. States are idle → resolving → connecting → synchronizing → ready → reconnecting or closed. Closing cancels tasks even while connecting, drains within a deadline and invalidates the epoch. Terminal kick, ban, changed trust and authentication failure require explicit action. Use one reconnect owner with bounded jitter and a cancel button.
- `transport` continuously polls its library, handles networking, exposes only normalized changes and command results. Its wire bookkeeping stays private. The session holds the sole app projection. No second native domain database. Validate permissions on the server and reconcile optimistic UI by request ID. Lost acknowledgement yields uncertain status, never automatic replay of writes.
- `store` owns atomic schema upgrades, preferences, drafts, identity references and optional encrypted history. Default to session-only message content and metadata-minimal recents. Separate by identity and server. Keychain or Keystore protects wrapping material. A protocol key needing software access lives decrypted only as long as necessary. Never assert hardware backing without evidence.

## ADR 2 · Versioned control boundary first

```text
open(config, platform_ports) -> Session
snapshot() -> {schema, epoch, revision, view}
submit(epoch, request_id, target, intent) -> Accepted | Rejected(error)
next_batch(after_revision, limit) async -> Delta(epoch, from, to, changes) | Resync
close() async -> Closed
```

An accepted submission only entered the queue. Correlate the final outcome in session state. Each delta starts at the caller's revision. On overflow, gap, cancellation or stale epoch, discard stale changes and resnapshot, including pending outcomes. Bound queues by count and bytes, coalesce level and progress changes, keep privacy commands independent of UI backpressure. Map failures to stable reason, retryability and safe context. No raw exceptions through FFI. One consumer per session, lifecycle-bound cancellation and idempotent close. Pin generator and runtime together. Additive schema changes need older-reader tests, breaking changes require a new version.

Try [UniFFI](https://mozilla.github.io/uniffi-rs/0.30/futures.html) for generated Kotlin and later Swift. Prefer it to handwritten JNI plus Swift glue if cancellation, memory, batching and packaging pass. Fallback is a small reviewed C ABI with opaque handles, explicit disposal and native wrappers using the same vectors. The coordinator owns signatures, generators, shared manifests, lockfiles and migrations.

**First merge after approval.** Publish versioned scenarios, fake clock, deterministic IDs, mock transport, key port, audio source and expected snapshots. A minimal synthetic sequence is `ready(A,7) → join(B) → denied → still A → link loss → late success(epoch 7) ignored → ready(A,8,muted)`. Add loss of acknowledgement, duplicate event, locked tree, empty/flooded room, denied mic, PTT interruption, transfer abort, unavailable share, picker cancellation and revoked share. Use the same serialized fixtures in Rust, Kotlin and eventually Swift. No packet traces from private sessions.

## ADR 3 · Audio and video data paths

Choose OS device I/O plus portable Rust processing over pushing PCM or full frames through generated object bindings. Android evaluates Oboe/AAudio and communication routing. Mac evaluates AVAudioSession and AVAudioEngine. Device callbacks copy into preallocated bounded single-producer/single-consumer rings via a narrow native interface. Silence on underrun, count overruns, no locks, allocation, I/O, logging or managed callbacks on the real-time thread. Quiesce callbacks before releasing buffers. Use monotonic timestamps, resample once where necessary, test 48 kHz / 20 ms Opus initially, and negotiate actual format. Jitter, concealment and mixing run off the UI thread. Select one echo-control path per route to avoid stacked processing.

Gate mic capture locally and check authorization again immediately before sending. Close gates synchronously on mute, PTT release, interruption, leave or permission loss. Drop queued stale frames. Deafen implies mute, undeafen never unexpectedly reopens the mic. Rebuild device routes muted. Background audio requires a deliberate ongoing session and platform permissions.

Separate screen capture, encoding, signaling, transport and rendering. Native surfaces and hardware codecs where supported. Android MediaProjection first. Mac selects ScreenCaptureKit where available and evaluates ReplayKit for older targets. No OS picker until the path, audience and policy are known. Validate stock peer negotiation independently of a local capture demo. Adapt bitrate and frame rate before compromising voice. Do not assume a particular WebRTC signaling scheme, relay availability or camera capability.

## ADR 4 · Direct compatibility with a replaceable adapter

Try ReSpeak behind a port before funding a clean implementation. Prefer a small reviewed upstream patch over a permanent fork. A failure of identity rights, compatibility, cancellation or maintenance triggers an independent adapter assessment. No falsified platform metadata or bypass. A mandatory gateway would add trust, latency and maintenance for every server. Keep core traffic direct. Any optional service needs its own consent, terms, failure isolation and principal decision. [Research and experiments](research.md) define exit tests.

## ADR 5 · Integration and ownership

Windows proves shared behavior and a polished native Android build. Mac proves iOS and iPadOS against identical session scenarios. Do not generate or implement an Apple front end on Windows. Use [isolated worktrees and direct Git integration](engineering-setup.md) from a verified commit on `codex/windows-integration`. PStack architect owns interface review, swarm only for independent scopes, arena for genuinely competing designs and interrogate for blind review under [pinned routing](pstack-routing.md). The coordinator scores ownership, safety, testability, responsiveness and interoperability separately. A sequential comparison cannot pass an independent review. Record accepted deviations, evidence, deciding principal and changed tests in the relevant ADR.
