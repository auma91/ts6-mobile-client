# Portable duplex ring proof

Run from the workspace root in PowerShell with the Windows Rust toolchain.
The first three lines keep MSVC temporary files under the build directory in
a restricted worktree.

```powershell
New-Item -ItemType Directory -Force -Path target | Out-Null
$env:TEMP = (Resolve-Path -LiteralPath target).Path
$env:TMP = $env:TEMP
cargo fmt -p ts6-audio -- --check
cargo clippy --locked --offline -p ts6-audio --all-targets --all-features -- -D warnings
cargo test --locked --offline -p ts6-audio
cargo test --locked --offline -p ts6-audio --release --test activation
cargo test --locked --offline -p ts6-audio --release --test duplex -- --nocapture
```

## Opt-in voice activation

Start muted. After an explicit user action and a successful session
`Intent::Press` with the current capture generation, claim the registration
once. `CaptureRegistrations::take()` keeps the existing PTT behavior.
`take_voice_activation(settings)` arms one talk burst. The callback discards
quiet frames until onset. No settings persist across registrations.

`VoiceActivation::new(open, hold, tail_frames)` requires
`1 <= hold < open <= 32768` and a tail of 0 through 5 frames. The thresholds
are linear RMS amplitudes in signed 16-bit PCM units. Each decision compares
the sum of 960 squared samples to `960 * threshold²` using 64-bit sums.
This handles -32768 without clipping, rounding or allocation.

- A frame at or above `open` starts transmission. Hysteresis keeps it open
  at or above `hold` and refreshes the tail.
- Below `hold`, admit at most the configured number of consecutive nonzero
  frames (20 ms each, at most 100 ms of PCM). The next quiet frame closes
  the ring. An all-zero frame after onset closes it immediately.
- Timestamp each device slice on the sender's monotonic clock. Before
  copying its first sample, check both the previous slice's end and the
  current frame start plus the buffered samples. A fractional offset can round
  to either adjacent millisecond. Allow at most 1 ms of drift from that
  interval. The slice containing a frame's first sample anchors that frame,
  including when the slice spans a boundary. Finishing a partial frame
  cannot shift the anchor for audio already buffered.
  Start the send clock at the first timestamp and advance by 20 ms
  per frame. Ignore one tick of rounding in either direction. Correct only
  excess drift before starting a frame, without retiming buffered or queued
  PCM. The 80 ms deadline uses this sample clock. A device that drifts beyond
  clock rounding requires resampling for sample-exact timing across callbacks.
  A rewind, gap, timestamp overflow or full-ring publication failure closes
  the ring, including while waiting for onset.

Closure invalidates queued PCM immediately. Use `CaptureSender::transmit_next`
for the synchronous send. It checks the original session token, frame age
and ring before handing off PCM. A send already admitted cannot be recalled.
The callback cannot mutate the session. When `CaptureSender::is_closed()`
becomes true, release the registration through `Control` if its token is
still current. For a mode or settings change, release **before** applying
the change. Quiesce the device and discard old PCM. After any closure,
including mute or interruption, require a fresh explicit press and claim.

[Activation tests](tests/activation.rs) exercise the real capture and send
path with synthetic PCM, including a full queue at silence, signed extremes,
threshold edges, timing gaps, mode changes and concurrent revocation.

## Duplex replay

[The replay](tests/duplex.rs) runs fake capture and playback devices on
separate threads. The session owner sends from the capture ring and queues
mixed PCM into the playback ring. During streaming, each 20 ms tick starts
both callbacks before the owner waits for either result. Each ring starts
the tick with one frame queued and room for another, so thread scheduling
does not change which samples are due.
The harness advances simulated time without sleeping.

## What must pass

Each of five fresh registrations uses a different seed (42 through 46).
Each replay includes these checks.

- Stall both consumers. Each ring accepts four frames. Capture drops three
  further frames and expires all four queued frames without sending.
  Playback drops two, renders the original four in order, then zero-fills
  exactly 960 missing samples. Both directions resume on fresh PCM.
- Send generated 1 kHz tones. At the synchronous send boundary verify the
  original registration, timestamp and every sample. Normal sends are
  20 ms old. A delayed send hits the inclusive 80 ms age limit.
- Play 2,000 synthetic 200 Hz frames with speech-like envelopes through the
  mixer. The seeded schedule removes three isolated frames per hundred and
  adds 0â€“30 ms of arrival delay, including reordering. Check every rendered
  frame, including the 60 half-amplitude repeats. Deliberately skip three
  mixer deadlines after the stream and require immediate recovery with no
  replay burst.
- Mute, release PTT, deafen, interrupt and close in successive runs. One
  frame is queued and another capture races each transition. Either race
  outcome is valid. No retired callback may publish after closure, and no
  queued frame may reach the send closure, even after a fresh press.
  Undeafen leaves the mic closed. The host stops playback and checks silence
  from the retired route without inflating underrun counts.

## Reading the output

The counters above are deterministic. The callback p99, maximum duration
and calls over 20 ms are host observations affected by scheduling and build
mode. They exclude device coordination and signal generation. The 60-second
wait per callback is a hang watchdog, separate from the simulated deadlines.
The older free-running contention test in `tests/capture.rs` retries full
and empty rings, so its overrun and underrun counts vary with scheduling.

## Related checks

Run `cargo test --locked --offline -p ts6-bindings --features native-audio --test facade duplex::`
to exercise both PCM directions through the Rust session owner with synthetic
permissions and transport. The worker sends each frame synchronously inside
`Session::transmit_next`. A Rust receive worker uses a fresh mixer and the
writer from `Session::start_playback` for each route. Keep both methods off
device callback threads. Session shutdown, room changes, interruptions,
deafening and route replacement retire the old playback endpoints. The host
still owns stream attribution, decoder and mixer disposal, callback quiescence
and buffers already submitted to hardware. These tests cover local PCM only.

The [allocator experiment](../../experiments/allocations/README.md) counts
Rust allocator operations during the callback bodies in a standalone
test process. The [Windows codec experiment](../../experiments/opus/README.md)
runs three Opus bitrates and checks recovery after simulated loss. Neither
test harness is part of the client.

These are synthetic checks. Speech intelligibility, system processing,
native allocation, network interoperability, device timing and physical
audio routes still need evidence.
