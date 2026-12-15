# Experiments, integration and release

All numbers are engineering targets, never measured results. Time boxes start once prerequisites are available. End each experiment with a reproducible result or a named blocker and fallback. Record baseline changes in the relevant decision record.

## Bounded experiments

| Owner and limit | Procedure and pass condition | On failure |
| --- | --- | --- |
| Integration · one day | Lock a contract, fake clock, mock ports and expected snapshots. Replay the same sequence twice. Identical revisions, errors and final state, including late events and overflow recovery | Fix ownership before splitting work |
| Protocol and rights · two days | Inspect fixed dependency revisions, authorization for truthful client identification and service use. On cleared lab endpoints compare a stock client and adapter for connect, tree, move, chat, denial, voice and disconnect. Repeat cancellation 30 times including setup. No abandoned occupied slots after negotiated timeout | Stop affected network path. Keep mock work moving. Document upstream fix, alternative adapter or rights blocker |
| Bindings · one day per platform | Generate a clean binding for each ABI. Replay 10,000 ordered changes, pause the consumer, induce resync, cancel 100 waits and close twice. Match final snapshot, no callback after close or growing handle count | Profile batching, then test narrow C fallback. Swift only on Mac |
| Audio · two days | Synthetic tone and speech, loss and jitter, duplex ring stress with deadlines, underrun counters and stale-frame checks. Compare system processing on/off on a real route. No callback allocation, deadlock or post-mute capture sent | Revise buffer or processing choice. Simulator result is provisional |
| Media · three days on Windows | Two authorized reference peers establish a positive control. Map stream discovery, consent, negotiation, codecs, address exposure, network path and teardown. Attempt stock → Android then Android → stock on one TS6 target. Compare a TS3 negative case. Record frame, audio and resource statistics | Classify rights, signaling, codec, network or capture gap. No claim for a local loopback. Preserve a separate media blocker |
| Native lifecycle · two days per platform | Join, lock, interrupt, unplug, select Bluetooth, reclaim focus, deny mic, disconnect and retry. Run 20 transitions. Capture only with consent, no stuck route or silent transmission | Narrow declared OS/device support with evidence or block candidate |

Use [Android microphone service rules](https://developer.android.com/develop/background-work/services/fgs/service-types), [MediaProjection consent](https://developer.android.com/media/grow/media-projection) and [Oboe guidance](https://developer.android.com/games/sdk/oboe/low-latency-audio). On Mac check the installed SDK against [ScreenCaptureKit](https://developer.apple.com/documentation/screencapturekit.md), [ReplayKit picker](https://developer.apple.com/documentation/replaykit/rpsystembroadcastpickerview.md) and [audio interruptions](https://developer.apple.com/documentation/avfaudio/handling-audio-interruptions). Validate actual OS support before picking minimum versions.

## Test pyramid and evidence

- Each integrated change runs repository setup checks, applicable formatting, lint, unit tests, contract replays, negative fixtures and clean build. Introduce Rust fmt, Clippy with warnings denied, locked workspace tests, Kotlin lint and Gradle tests with the first real targets. Add ABI load checks, Compose semantics and screenshot diffs on representative sizes. Add Xcode build, XCTest and UI automation on Mac. Pin tools and dependencies. CI must not need a personal server account.
- Integration runs controlled clocks, cancellation, parser fuzzing, loss, reorder, jitter, server restart, concurrent transfers, offline recovery, storage rollback and long lists. Use synthetic identities, audio and images. Require a reviewed visual diff for changes in navigation, voice, privacy or type scaling.
- Lab matrix crosses TS3 and TS6 with hosted and self-hosted targets where authorized. Require at least one of each generation and each deployment type for a core candidate. Exercise each claimed combination. Mark inaccessible cells unverified. Record server build, configuration, storage mode, channel codec, membership, stock peer version, device/OS/ABI, network profile, candidate SHA, steps, expected vs actual, redacted artifact and issue/CI link. Retest after a protocol upgrade.
- Use a physical mid-range Android and a second supported device covering the oldest and current supported OS releases. On Mac use physical iPhone and iPad, with simulator coverage for size and OS gaps. Include Bluetooth and speaker, wired where available, Wi-Fi to cellular, low bandwidth and battery saver. A desktop test or emulator cannot pass hardware gates.

## Candidate gates

| Gate | Minimum evidence |
| --- | --- |
| Core correctness | All [Core rows](product.md) pass on the declared matrix. 30 connect/leave cycles, 60-minute duplex session, forced reconnect, rejected commands and interruption tests. No duplicate sends, wrong target, stuck slot, crash, ANR or lost identity. File hashes match. Unsupported controls are absent or explained |
| Voice quality | Measure 30 audible markers via acoustic loopback on a controlled LAN with network RTT under 20 ms. Wired or speaker mouth-to-ear p95 ≤200 ms. Report Bluetooth separately. At 3% seeded packet loss and 30 ms jitter maintain intelligible two-way speech with no permanent stall. Confirm zero unauthorized audio and bounded queues. Compare route, CPU, battery and thermal traces with a voice-only baseline |
| Interaction | On the reference device, 100 taps under call load give p95 local feedback ≤100 ms. At 60 Hz ≥95% of frames meet 16.7 ms during a 60-second scripted scroll with 500 channels and 1,000 members. Inspect stalls and peak memory during resize and share. No unbounded growth over repeated join/leave |
| Visual quality and usability | Review [design](../DESIGN.md) state by state, light and dark, narrow phone, tablet, RTL, reduced motion and 200% type. No clipped essential actions or blocked composer. VoiceOver or TalkBack and keyboard can finish the core flow. At least four of five first-time testers independently connect, join muted, chat and return. All identify mic state and find Stop during sharing. For a core-only build test Stop on the design prototype and repeat live before media sign-off |
| Media | Real stock desktop peer can watch the mobile share and vice versa for 20 minutes each. On a capable device and uncongested link demonstrate 720p30 as a reference target, test 1080p and 60 fps where negotiated, log actual output and dropped frames. Show bandwidth adaptation protecting speech, portrait/landscape recovery, denied audio, receiver departure, visible Stop and OS revoke. No queued frames sent after stop. Never cap by tier |
| Trust and distribution | Pass [threat cases](threat-model.md), independent review, clean install, upgrade, backup recovery and rollback rehearsal. Zero unresolved critical/high safety, privacy, security, data-loss or core-flow blockers. Document lesser defects. Reproduce a signed build from a clean checkout, verify signature, notices, source availability, dependency inventory, service permissions and privacy disclosures. No embedded private material |

## Mobile comparison

Run the following journeys against an official desktop peer. For any direct comparison use the same server build, permissions, network profile and test media. Record each device, client build, outcome and failure. Mark untested comparisons unknown. Compare desktop and mobile task completion separately from hardware performance.

- **Return to a busy room.** Join muted from a bookmark, verify membership, send a private reply and a channel message, then interrupt connectivity during a move. Confirm the room and recipients with the peer after reconnect. Require zero misdirected or duplicate sends, no rejected session reused and no audio until fresh authorization. A denied action explains its cause and next step when known.
- **Stay in control.** During a call, open chat, type a draft, change audio route, receive a file and return to the room. Verify the file digest, draft, scroll position, active speaker and mute state. Apply the voice and interaction budgets above under this load. Count taps and navigation errors. Mute and Stop must each take one tap from the minimized call while sharing.
- **Share without leaking audio.** Follow the [silent video check](compatibility.md#silent-video-check). Repeat while another member is speaking. Voice stays intelligible, and stopping the share leaves the call connected. Include an already running stream, a declined request and a viewer who leaves during setup.

## Machine gates and exit

**Coverage review.** Before either platform qualifies as a release candidate, reconcile the [desktop and Discord workflow inventory](compatibility.md) with the current stock client. Attach per-operation evidence for every feasible feature, including administration, multi-server voice isolation, rich messaging, customization, calls and streaming. No unverified results or outstanding implementation gaps in claimed coverage. Document demonstrable external limits, useful mobile adaptations and retest triggers. Escalate material scope loss to the owner. A simulated flow cannot pass a device gate.

**Windows.** Target a signed Android RC that passes all applicable candidate gates, live media and coverage review. A core-only build is an internal integration checkpoint. The existing preview is a recovery point. Continue Windows work until the shared engine is ready for transfer. Distribution is a separate maintainer action.

### Shared engine handoff readiness

Keep the Android limit in place until the shared Rust client is substantially complete and ready for the Mac phase. Record both outcomes on [the Windows milestone](https://github.com/auma91/ts6-mobile-client/issues/2).

1. On the owner's authorized server, demonstrate truthful client identification, authenticated login, populated channels and members, a muted join, text and intelligible voice in both directions with a consenting stock peer, reconnect and clean disconnect. Redact secrets and identifying details. Record TS3 compatibility and TS6 features separately.
2. Verify the reviewed Rust changes are integrated into protected master and reproducible from a clean checkout. Reconcile remaining Windows work against the product and release gates, then update the handoff with current evidence. Keep all unmet Android release gates open.

When external access blocks a step, report the precise gap and continue independent Windows work. If no independent work remains, report the block and retain the cap. The earlier preview, a mock peer or a successful CI run alone cannot complete this handoff.

**Handoff.** Record exact pushed SHA, clean worktree, issue and commit links, toolchain pins, lockfiles, fixture digests, generated-binding recipe, matrix, Android artifact hash, failures and next unblocked work. Transfer private originals separately with consent. No signing secrets or personal data in Git. A preview handoff preserves failed gates. On a fresh Mac clone repeat [bootstrap](macos-setup.md), routing check and locked Rust replay. Compare snapshot digests before Apple work.

**Mac.** Build native Swift bindings, phone and tablet shells, secure storage, audio, lifecycle and screen capture. Rerun the matrix with stock peers and cross-mobile calls. Run GStack `ios-qa` and `ios-design-review` during integration and final polish on both device classes. Record findings and retests, run `ios-clean` and inspect Release contents. Apple release requires the same applicable gates, media proof, signed archive and a native accessibility and visual review. Never waive platform-specific failures on the strength of Android results.
