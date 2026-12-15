# Rust audio callback allocation check

This standalone Cargo workspace checks issue #6 with synthetic 48 kHz mono
PCM and a mock session. Only the test executable links the allocator observer.
The two development dependencies are local paths. No device or server is used.

## Reproduce on Windows

Run in PowerShell from `experiments/allocations` with the Windows MSVC Rust
toolchain. These settings keep build output and temporary files under the
experiment's ignored `target` directory.

```powershell
New-Item -ItemType Directory -Force -Path target | Out-Null
$env:CARGO_TARGET_DIR = (Resolve-Path -LiteralPath target).Path
$env:TEMP = $env:CARGO_TARGET_DIR
$env:TMP = $env:TEMP
$env:CARGO_NET_OFFLINE = "true"
$env:CARGO_BUILD_JOBS = "2"
cargo fmt --all -- --check
cargo clippy --locked --offline --all-targets --all-features -j 2 -- -D warnings -D clippy::undocumented_unsafe_blocks
cargo clippy --release --locked --offline --all-targets --all-features -j 2 -- -D warnings -D clippy::undocumented_unsafe_blocks
cargo test --locked --offline -j 2
cargo test --release --locked --offline -j 2
```

## What the test measures

Cargo starts [one test executable](callbacks.rs) with the standard test
harness disabled. It starts no worker threads. The build job count does
not affect this isolation. The [observer](observer.rs) counts calls to the
Rust global allocator and forwards each one to `System`. The counters are
process-wide, so keep this replay single-threaded.

The test clears counters immediately before each `CaptureCallback::capture`
or `PlaybackCallback::render` invocation and collects them immediately after.
Registration, queueing, draining, stopping, assertions, printing and endpoint
destruction are outside these windows. A positive control grows and drops a
vector and creates and drops a zero-filled vector through the same measurement
path. The run fails if any allocator method goes undetected, including when
optimization removes a required probe operation.

The activation check measures six calls per registration across 2,000 fresh
registrations. It starts below threshold, opens across a split frame, verifies
an admitted send and queues one quiet tail frame. The next call retires the
registration through tail expiry, silence, a timing gap or overflow. A final
call exercises the retired callback. The probe requires 12,000 calls, zero
allocator traffic and no transmission after closure.

Each of 2,000 separate PTT rounds fills both four-frame rings, rejects one extra frame
per ring, and drains them in order. The test checks split and multi-frame
copies, capture timestamps, every delivered sample, and silence for both a
17-sample shortfall and a whole missing frame. Reusing the rings exercises
cursor wraparound and recovery. The test then interrupts capture and stops
playback with partial and queued PCM. It checks the retired callbacks once
before restart and 1,999 times afterward. Old capture cannot send, old
playback stays silent without counting underruns, and fresh endpoints work.

## Original PTT and playback result

Debug and release produced the same counts per run on
`x86_64-pc-windows-msvc`, Rust 1.100.1, with the audio and session crates
from `8f9074d06e448b7808d976ecac0a2de3a66c0cc0`.

| Window | Invocations | alloc | alloc_zeroed | realloc | dealloc |
| --- | ---: | ---: | ---: | ---: | ---: |
| Positive control | 1 | 1 | 1 | 1 | 2 |
| Capture | 8,002 | 0 | 0 | 0 | 0 |
| Render | 8,002 | 0 | 0 | 0 | 0 |
| Retired capture | 2,000 | 0 | 0 | 0 | 0 |
| Retired render | 2,000 | 0 | 0 | 0 | 0 |

Zero means no Rust global allocator calls were observed in these 20,004
callback invocations. Compiler optimizations can change which allocations
occur despite `black_box`. Direct system or native allocations bypassing the
observer remain invisible. This check cannot establish device behavior,
deadline compliance, freedom from locks or races, or overall real-time safety.
