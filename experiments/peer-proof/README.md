# Offline peer proof and key agreement for [#10](https://github.com/auma91/ts6-mobile-client/issues/10)

**A signed license is replayable.** The same bytes and signature pass twice.
The signature does not bind beta, the current exchange or its endpoint. It
cannot prove current possession of the signing key, validate the license
chain, confer trust or authorize use or disclosure of a saved identity.
Keep live use blocked. This isolated library has no login, transport, logging,
key store or authenticated peer output.

## What the checks cover

- `OsDisposable` implements the [Init1 provider](../../crates/session/src/transport/init1/response.rs).
  Each call draws a 32-byte candidate from the OS and uses RustCrypto to
  reject zero or out-of-range scalars and derive a valid P-256 point. The
  local retry limit is eight draws. The secret key leaves scope and the
  candidate buffer is zeroized before drawing ten separate alpha bytes.
  Any entropy failure ends the call immediately. Only public coordinates
  and alpha reach the session. The Edwards exchange below draws independent
  randomness and never uses the discarded P-256 secret.
- `check_license_signature` takes decoded `initivexpand2` fields and a
  separately supplied canonical TS3 public key pin. The caller must obtain
  the pin independently and reject missing fields. Never derive the pin
  from the reply. Legacy replies, absent pins, empty fields and mismatches
  fail. For an issued response, the bridge uses the session crate's command
  parser and Base64 decoder.
- Omega must be exactly one short-form DER sequence containing the public
  BIT STRING with contents `07 00`, INTEGER 32 and two minimal nonnegative
  INTEGERs of at most 32 magnitude bytes each. RustCrypto checks the point.
  Byte equality with this canonical encoding also enforces canonicality
  of the external pin.
- The signature must round-trip as DER (8–72 bytes). P-256 ECDSA verifies
  SHA-256 over only the original decoded license bytes. The experiment
  accepts 1–4096 bytes as a local work bound. This limit makes no claim
  about server limits, license syntax, expiry or issuer authority.

## Scoped Init1 handoff

[`derive_candidate`](handshake.rs) consumes the issued Init1 `Response` with
the original callback attempt, actual source address and port, and one
complete deframed `initivexpand2` command. It uses `Response::into_expansion`
to obtain the original client alpha and decode omega, license, proof and
beta from that command. Supply the P-256 pin and authorized Edwards root
from independent configuration. There is no built-in root or enrollment.

Run the bridge on the serialized setup owner. The activation callback must
read the current attempt, endpoint and Unix seconds on every call. Return
`None` on cancellation or uncertainty. The bridge checks activation before
parsing and before and after agreement. The original Init1 clock and
absolute deadline travel with the expansion, so the caller supplies no
replacement clock or timeout. The work is synchronous. A failed final
check drops the result.

`CandidateSession::into_material` consumes the candidate on every outcome.
It checks the receiving attempt and endpoint, reads activation again and
checks both the original monotonic deadline and the license window. Use
the material immediately on that setup and drop any pending candidate on
cancellation. The material remains unconfirmed even when every check passes.

## Disposable identity offset

After issuing step 4, call `begin_identity_level` once on the same key.
Supply the approved target (0 through 8). Poll with the issued response's
origin, attempt and destination, checking the original deadline and owner
around every turn. Dropping the work cancels it. Exhaustion of the 2048
offset budget ends this attempt. A randomly generated identity can exhaust
the budget. Never silently lower the level or start another search.

The [offset calculation](handshake/clientek/level.rs) follows the
[public identity format](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/identity.ts#L159-L163).
Hash the unescaped, padded Base64 of the issued public point's canonical
TS3 encoding followed by the unsigned decimal offset. Count zero bits
starting at the low bit of byte zero. The result stays on this key and
is discarded with local proof inspection. It establishes no trust and
cannot authorize a login.

## Disposable clientek self-check

For a synthetic exchange only, use [`DisposableClientEk::prepare`](handshake/clientek.rs)
with the solved challenge, original attempt and endpoint. Init1 checks the
attempt, endpoint and deadline before the provider draws a fresh P-256 key
from OS entropy (at most eight scalar draws) and a separate ten-byte alpha.
If the deadline passes during generation, timeout takes precedence over an
entropy error. Keep the returned pair together on the serialized setup owner. Issue
the response locally with `first`, then consume it with `derive_candidate`.
Drop both halves on cancellation, expiry or failure. The existing
`OsDisposable` path still discards its key before drawing alpha.

`DisposableClientEk::inspect` consumes the key and candidate on every outcome.
It compares both original step-4 coordinates and alpha with the locally
generated values. The candidate supplies the exact 32-byte Edwards public
key and 54-byte beta used in agreement. The disposable key signs their
concatenation with P-256 ECDSA and SHA-256, then leaves scope. The local
command is `clientek ek=<public> proof=<DER signature>` with standard padded
Base64 and each slash escaped as `\/`. The command fits in 299 bytes.
Fresh checks of the attempt, endpoint, cancellation, original deadline
and license window bracket both signing and local verification. Only a
success or error returns. The separate `stage_exchange` API requires completed identity work and
runs a bounded local framing callback after the same verification. It
returns the original candidate, callback result and identity offset only
after the live checks pass. The callback must have no external effects.
The connection owner separately authorizes any disposable proof I/O.

This self-check shows that the disposable key matches the issued point.
Anyone can replay a signed license and supply a different beta. The proof
does not establish server possession, grant trust, record approval, authorize
disclosure or permit a login. There is no send path or saved identity here.

## Local agreement only

[`derive_exchange`](exchange.rs) requires the original decoded reply,
the independent P-256 pin, an externally authorized 32-byte Edwards root,
the same ten local alpha bytes used in Init1 and exactly 54 server beta
bytes. There is no default root. It runs `check_license_signature` over the
incoming omega, proof and license fields before interpreting the license.
The parser uses that same byte slice throughout.

The caller must check cancellation, the original attempt, endpoint, scope
and monotonic setup deadline on each callback. Return `None` on any change,
uncertainty or deadline reached. Otherwise return current Unix seconds for
license validity. These checks run before work and again before releasing
material. A failed final check drops the result. The callback cannot make
this synchronous operation interruptible or validate its own provenance.

### Compatibility assumptions

- The [parser](license.rs) accepts version 1 and one to eight complete blocks.
  The 42-byte header has key kind zero, a compressed Edwards point, a type
  byte and two big-endian u32 offsets from Unix second `0x50e22700`.
  Each window includes its start and excludes its end. The Unix samples
  during agreement and handoff must fall inside every window.
- Intermediate (0) and Server (2) skip four and five bytes respectively,
  then consume an issuer through the first NUL. Ts5Server (8) has a server
  type, a property count and that many length-prefixed byte strings, with
  one byte for each type, count and length. Issuers and properties are
  opaque. This experiment requires exactly one final Ephemeral (32) with
  no payload. Unsupported forms, truncation and trailing bytes fail.
- The root and every block key must round-trip canonically and belong to
  the prime-order subgroup, excluding the identity. For each exact block
  excluding its key-kind byte, take the first 32 bytes of SHA-512 and
  clamp as an Ed25519 scalar. Add its product with the block point to the
  parent, starting at the root. This uses the net positive sign of the
  reference's two negations. Reject cancellation to the identity at
  every step. These conservative checks may exclude compatible inputs.
- A fresh OS draw supplies a clamped scalar for Edwards base multiplication
  and agreement with the accumulated point. SHA-512 of the compressed shared
  point, XORed with `alpha || beta`, gives the 64-byte session IV.
  `SessionMaterial` exposes borrowed public and IV bytes only. It has no
  `Debug` or `Clone`. Zeroizing guards cover the draw, scalar, shared point,
  its encoding and IV. They cannot guarantee erasure of library internals,
  compiler temporaries, register copies or copies made by callers.

Key accumulation checks no issuer authority, delegation, block ordering
beyond the terminal rule, revocation or entitlement. A different valid
root can produce a different key without a signature failure. No key
confirmation binds the result to a live server or identity. Never treat
success as permission to log in, emit a client key or send an identity proof.

## Reproduce locally

From this directory with the locked packages already cached, run

```powershell
cargo test --locked --offline -j2
cargo clippy --locked --offline -j2 --all-targets -- -D warnings -D clippy::unwrap_used
cargo fmt --check
```

On a restricted Windows checkout, create the ignored `target` directory if
needed and set the shell's `TEMP`, `TMP` and `CARGO_TARGET_DIR` to its
absolute path before running Cargo.

[Tests](tests.rs) synthesize keys, binary messages and DER signatures at
runtime using the dependency's signing API. They cover OS generation,
injected entropy failures, rejection sampling, malformed DER, off-curve
points, pin substitution, modified bytes, size limits, legacy rejection
and replay. [Agreement tests](agreement_tests.rs) also cover signed synthetic
blocks, bad lengths and points, cancellation to the identity, time boundaries
and expired setup. The fixed answers came from independent offline BigInt
Edwards arithmetic and SHA-512. For base point B the root was 2B and the
four block points were 3B, 5B, 7B and 11B. The synthetic server added the
weighted scalars to 2 and multiplied the client public point by that sum.
The client draw was 32 repetitions of `a5` hex and the mask was bytes 0
through 63. Tests use no network, vendor fixtures or private inputs and
establish local behavior only.

[Handoff tests](handshake/tests.rs) use the public resolver and `Opening`
to issue step 4, then feed a synthetic signed expansion command through
the bridge. They compare the derived IV with the synthetic server's own
agreement and cover source, pin, scope and deadline failures through handoff.
[Disposable proof tests](handshake/clientek_tests.rs) decode the issued
point and generated command, verify the exact signed bytes, substitute
coordinates and alpha independently, and cancel at each check.

## Sources and dependencies

Behavioral references from HoneyBBQ at `bbf22d8bc5323c33399cc71fb2e076588b757323`
include the [clientek proof and command](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake.ts),
[second handshake](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/crypt-init2.ts),
[license blocks](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/license.ts),
[session cryptography](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/crypt.ts),
[identity encoding](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/identity.ts)
and [cryptographic primitives](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/primitives.ts).
See the [MIT notice](../../third-party/HoneyBBQ/LICENSE) and the
[session wire description](../../docs/init1.md). No upstream source,
vendor trust anchors or version signatures are bundled here.

The nested workspace and [offline lock](Cargo.lock) keep the root graph
unchanged. The [manifest](Cargo.toml) uses the local Apache-2.0 session crate,
[getrandom 0.2.17](https://crates.io/crates/getrandom/0.2.17) for OS entropy,
[p256 0.13.2](https://crates.io/crates/p256/0.13.2) for ECDSA,
[curve25519-dalek 4.1.3](https://crates.io/crates/curve25519-dalek/4.1.3)
for Edwards arithmetic, [sha2 0.10.9](https://crates.io/crates/sha2/0.10.9)
for SHA-512, [sha1 0.10.7](https://crates.io/crates/sha1/0.10.7)
(MIT or Apache-2.0) only for protocol identity work and
[zeroize 1.9.2](https://crates.io/crates/zeroize/1.9.2)
for buffer guards. The original P-256 experiment checked its registry
versions and checksums against the [inventory](../../docs/protocol-dependencies.csv)
and the Windows-unused WASI entry against the [research lock](../../docs/protocol-research.lock).
The coordinator checked the added packages against registry metadata,
license declarations and archives. Keep this experiment nonshipping
pending separate review of dependencies, notices and trust design.
