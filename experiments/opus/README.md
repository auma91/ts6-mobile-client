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
