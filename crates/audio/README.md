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
cargo test --locked --offline -p ts6-audio --release --test duplex -- --nocapture
```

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
