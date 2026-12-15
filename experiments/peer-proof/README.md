# Offline P-256 experiment for [#10](https://github.com/auma91/ts6-mobile-client/issues/10)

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
  and alpha reach the session. The experiment cannot complete a key exchange
  with the discarded secret. No guarantee covers compiler or register copies.
- `check_license_signature` takes decoded `initivexpand2` fields and a
  separately supplied canonical TS3 public key pin. The caller must obtain
  the pin independently and reject missing fields. Never derive the pin
  from the reply. Legacy replies, absent pins, empty fields and mismatches
  fail. There is no first-use enrollment, command parser or Base64 decoder.
- Omega must be exactly one short-form DER sequence containing the public
  BIT STRING with contents `07 00`, INTEGER 32 and two minimal nonnegative
  INTEGERs of at most 32 magnitude bytes each. RustCrypto checks the point.
  Byte equality with this canonical encoding also enforces canonicality
  of the external pin.
- The signature must round-trip as DER (8–72 bytes). P-256 ECDSA verifies
  SHA-256 over only the original decoded license bytes. The experiment
  accepts 1–4096 bytes as a local work bound. This limit makes no claim
  about server limits, license syntax, expiry or issuer authority.

## Reproduce locally

From this directory with the locked packages already cached, run

```powershell
cargo test --locked --offline -j2
cargo clippy --locked --offline -j2 --all-targets -- -D warnings -D clippy::unwrap_used
```

On a restricted Windows checkout, create the ignored `target` directory if
needed and set the shell's `TEMP`, `TMP` and `CARGO_TARGET_DIR` to its
absolute path before running Cargo.

[Tests](tests.rs) synthesize keys, binary messages and DER signatures at
runtime using the dependency's signing API. They cover OS generation,
injected entropy failures, rejection sampling, malformed DER, off-curve
points, pin substitution, modified bytes, size limits, legacy rejection
and replay. They use no network, vendor fixtures or private inputs. These
tests establish local behavior only.

## Sources and dependencies

Behavioral references from HoneyBBQ at `bbf22d8bc5323c33399cc71fb2e076588b757323`
include the [second handshake](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/crypt-init2.ts),
[identity encoding](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/identity.ts)
and [cryptographic primitives](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/primitives.ts).
See the [MIT notice](../../third-party/HoneyBBQ/LICENSE) and the
[session wire description](../../docs/init1.md). No upstream source,
vendor trust anchors or version signatures are bundled here.

The nested workspace and [offline lock](Cargo.lock) keep the root graph
unchanged. Direct dependencies are the local Apache-2.0 session crate,
[getrandom 0.2.17](https://crates.io/crates/getrandom/0.2.17) for OS entropy
and [p256 0.13.2](https://crates.io/crates/p256/0.13.2) with defaults off and
`ecdsa` enabled. Both registry crates offer Apache-2.0 or MIT. The buffer
guard uses the elliptic-curve re-export of zeroize. Registry versions and
checksums match the [inventory](../../docs/protocol-dependencies.csv)
except for the Windows-unused WASI target entry, checked against the
[research lock](../../docs/protocol-research.lock). Keep this experiment
nonshipping pending separate review of dependencies, notices and trust design.
