# Windows Opus experiment

This separate Cargo workspace runs a synthetic 48 kHz mono fixture through
the reference codec and the portable playback queue. It ships no native
library and adds no dependency to the client. The release artifact and
device decisions remain open.

## Reproduce offline

Use Python 3.12 or newer, Visual Studio 2022 C++ tools, CMake 3.31.6 and
the project's x86_64 MSVC Rust toolchain. During authorized setup, cache the
locked crates and save the [official Opus 1.6.1 source](https://opus-codec.org/downloads/)
under the ignored path below. The [Xiph mirror](https://ftp.osuosl.org/pub/xiph/releases/opus/opus-1.6.1.tar.gz)
serves the same archive. The verifier checks its SHA-256 before extraction.

```powershell
cargo fetch --locked --manifest-path experiments/opus/Cargo.toml
python -IB experiments/opus/verify.py .audit/codec/archive.tar.gz
```

Pass `--cmake` with the full executable path if needed. The second command
builds in a new ignored target directory on each run and retains it for
inspection. It requests a static hardened Release build, pins the install
prefix for audiopus_sys and disables pkg-config. Run through the verifier
to avoid default library discovery or a bundled build. The linked library
must identify as libopus 1.6.1. Compare the source digest, version and
checks across hosts. MSVC library hashes can differ between build trees.

The reference codec uses the [Opus license](https://opus-codec.org/license/).
The pinned audiopus 0.3.0-rc.0 and audiopus_sys 0.2.2 crates declare ISC.
Check the full dependency inventory, licenses and required notices before
considering distribution. The Rust wrapper is a prerelease. This probe
does not qualify it for use on untrusted inputs.

## Interpret the result

The [room playout test](room.rs) routes two local Opus streams through
the visible roster and the room speech decoder. Each speaker contributes
64 frames of 20 ms, crosses sequence rollover and sends a burst end marker.
The mixer output must match the saturated sum of two independent reference
decoders sample by sample after the jitter delay. The marker tick must be
silent. A fixed bank gives each active speaker independent codec history.
Only locally generated packets reach this test adapter. The setup, room,
speaker mapping and packet origin are synthetic. This test cannot verify
remote authentication, burst provenance or microphone and speaker routes.

Each of three target bitrates runs 1,000 deterministic 20 ms tone frames.
The test drops 30 isolated packets per rate and requests packet loss
concealment from the decoder. It checks sample counts, bit-exact transfer
from decoder to playback, audible signal on the next received frame and
silence after stop. Recovery counts indicate resumed non-silent output.
They do not measure speech intelligibility or concealment quality.

The packet checks cover size, channel count and duration for this fixture.
The 256-byte output buffer is a local test constraint. The printed p95
covers encode, header checks and decode, excluding synthesis, playback,
device scheduling, transport and algorithmic lookahead. The late counter
records elapsed times of 20 ms or longer. On Windows MSVC 19.44 the upstream
build reported D9002 for an ignored `-msse4.1` option. No SIMD performance
claim follows. Live framing, speech, duplex latency, device processing
and platform redistribution remain separate gates.

## Native Session room speech

The [Session room fixture](session_room.rs) gives the talker and listener
separate native sessions. The listener completes a synthetic move into the
room with capture closed. Each session binds its own enter-view roster.
`transmit_room_next` encodes generated 48 kHz mono PCM at 32 kbit/s into a
buffer capped at 256 bytes. The in-process fixture inserts the sender slot
in the deframed server layout and attaches the original receiver scope,
roster stamp, route and burst labels. These labels model authenticated
parent evidence for the fixture.

`receive_room_packet` admits the fixture to the room worker. `play_room_due`
decodes with the same bounded per-speaker bank used by the room playout test
and queues PCM for the playback callback. The callback samples must match
an independent local decoder. The worker stops playback before publishing
the replacement roster. Immediately after publication the test checks silence
from the retired callback with a partially rendered frame, rejects a packet
from the retired route and checks that the fresh callback stays silent at
the old queued frame's deadline. The fresh route then plays a new burst
after the jitter delay while the listener remains muted. The fixture uses
generated PCM, local codec calls and a synthetic clock throughout.

## Two-way loopback

The verifier also runs `duplex::opus_duplex_over_loopback`. Two Rust
sessions have separate encoders, decoders and connected IPv4 loopback
sockets on ephemeral ports. Each sends 1,000 frames at 32 kbit/s. Capture
timestamps, arrivals and playout deadlines use synthetic 20 ms ticks.
Both sends occur before either receive. Every received datagram must match
the peer's generated bytes before the decoder sees it.

The 400 Hz and 900 Hz tones travel in opposite directions through capture,
Opus, UDP, decoding, the jitter buffer, mixer and playback. After the initial
40 ms playout delay, each output must contain a remote tone with more than
four times the magnitude of its local tone. Both routes must go silent on
interruption with queued PCM. The two-second receive timeout is a watchdog.
Setup, permissions, time and device input are synthetic. No TeamSpeak framing,
authentication, external server, native device or real-time latency is tested.

## Windows paired speech checks

With both standalone manifests cached, add `--paired-speech` to the verifier
command above. This selects the memory-only Windows speech checks and builds
the optional `lab-speech` adapter offline. It never launches a client or
requests credentials. The default compatibility binary has no voice send mode.

This check also builds the Windows `voice_peer` example. Both sides of the
x86_64 lab use floating-point Opus with intrinsics disabled because a
different encoder path can change packet bytes. On the same build host,
`python -IB bindings/android/generate_lab.py --paired-speech .audit/codec/archive.tar.gz`
builds the matching debug binding from the pinned archive. It needs Android
SDK CMake 3.31.6 and NDK 30.0.16248370. Neither command connects or installs
an app. Keep generated libraries and fixtures out of Git.

Two fixed System.Speech phrases exercise capture gates, loss and sequence
checks. The observer matches a frame to its locally generated bytes before
decoding the local copy. The energy envelope can distinguish the phrases.
It cannot establish intelligibility, speaker identity or physical playback.

Any future live test needs a separately authorized, access-restricted test
room and explicit agreement to synthetic plaintext voice. The SDK sends
unencrypted voice. The adapter checks the reported policy and never changes
it. SDK enqueue cannot prove transmission or revoke an already queued frame.
Keep official-client interoperability, hardware and shipping approval separate.
