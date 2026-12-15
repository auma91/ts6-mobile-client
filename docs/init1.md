# Opening a connection before client identification

[Issue #10](https://github.com/auma91/ts6-mobile-client/issues/10) covers the full connection. The [Rust opening exchange](../crates/session/src/transport/init1.rs) handles the first two Init1 round trips. The caller can then solve the **unauthenticated challenge** locally. No answer is sent. Keep the live runtime disabled. A response, a solved puzzle, a well-formed build signature and a passing loopback run do not prove server identity or successful login.

## What runs

- The existing resolver yields a one-use preview. Only after the session driver approves it should the backend call `Resolver::begin_init1` in `Backend::acquire`. This consumes the approved address and original deadline. Use a clock clone backed by the same monotonic source.
- Give each connection its own exchange, socket and fresh OS-generated nonce. Send only the current datagram on that socket. Pass the original attempt and actual source of complete incoming datagrams to `receive`. Never truncate a larger packet to the expected size or retag callbacks across attempts.
- The exchange checks direction, step, packet size, address, attempt and nonce echo. Retries reuse the current packet and expire against the original setup deadline. A complete challenge closes the datagram exchange. Cancel by dropping the current operation and closing its socket.
- Nothing here computes an identity proof, submits a password, responds with a client key, yields `AuthenticatedPeer`, or opens the microphone. The release library has no new dependencies or network side effects.

## Solving the public puzzle

1. When `Opening::receive` returns `Some(challenge)`, call `opening.into_puzzle(challenge)` once. The opening retains a copy of the accepted fields to check this handoff. A changed server, epoch or deadline fails with `Stale`, a changed address or port with `Endpoint`, and altered puzzle or opaque bytes with `Protocol`. An opening without an accepted challenge returns `InvalidState`.
2. Call [`Puzzle::poll(budget)`](../crates/session/src/transport/init1/puzzle.rs) on the serialized owner loop. A poll runs at most 64 squarings, further limited by the requested round count and remaining work. Zero budget can finish level zero. Otherwise it makes no progress. On `Pending`, yield and schedule another turn. There is no waker, thread or queued task. Dropping the puzzle cancels all remaining work.
3. The original monotonic clock and deadline apply at handoff and before and after each slice. A slice can run across the deadline, but reaching or passing it returns `Timeout` and discards the answer. The round cap bounds work per call, with no guarantee that the full puzzle fits the setup time. Every `Ready` is terminal. Further polls return `InvalidState`.
4. Success yields one opaque `SolvedChallenge`. A future adapter can consume it with `into_parts()` to recover the original attempt, endpoint, deadline, input fields, 100 opaque bytes and 64-byte answer. Recheck the active connection and time before use. Keep these values out of diagnostics.

The rule follows HoneyBBQ's [`solveRsaChallenge`](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/crypt.ts). Read `x` and `n` as unsigned 64-byte big-endian integers. Receipt rejects `n = 0` at every level and levels above 4,000,000 with `Protocol`. Start with `y = x`. Repeat `y = y² mod n` exactly `level` times. Return 64 bytes in big-endian order with leading zero padding. Level zero preserves every input byte even when `x >= n`.

The [fixed-width implementation](../crates/session/src/transport/init1/puzzle/arithmetic.rs) uses eight 64-bit words, a double-width product and normalized long division for both odd and even moduli. Its timing depends on the public inputs. Never use it with secrets or for identity operations.

## Why login is still open

HoneyBBQ's [opening handshake](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/crypt-handshake.ts#L135-L190) uses a client public key in a later step. Its [client initialization](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake.ts#L105-L141) has a desktop default. These are separate concerns. The user identity represents a person on the server. The signed version identifies the client build.

The mobile port requires an explicit build descriptor with a platform, version, nonzero wire revision and a structurally valid signature. It uses only the revision in the opening datagrams. The caller must independently verify the origin, rights and authenticity of build metadata. Tests use invented bytes with no standing outside the fixtures.

Before live use, establish a truthful authorized mobile build and a reviewed way to check the peer before disclosing a saved identity or proof. Verify credential handling separately. Resolve response framing, key establishment and authenticated session framing against the [protocol requirements](protocol-provenance.md). Do not infer TS6 capabilities from a shared setup sequence.

## Verification and provenance

```powershell
cargo test --locked --offline -p ts6-session --lib init1 -j 3
cargo run --offline --locked -p ts6-session --release --example init1_loopback
```

The [socket-free puzzle tests](../crates/session/src/transport/init1/puzzle_tests.rs) use synthetic inputs. For positive levels the independent Python oracle is `pow(int.from_bytes(x, "big"), 1 << level, int.from_bytes(n, "big")).to_bytes(64, "big")`. The vectors cover full-width odd and even divisors and shorter significant lengths. Level zero has a separate unreduced test.

The [example](../crates/session/examples/init1_loopback.rs) uses only IPv4 loopback with two temporary UDP sockets, an invented mobile build and a synthetic peer. It accepts no destinations or secrets. It checks 30 exchanges, including the client headers, nonce echo, returned challenge and absence of a later send. It stops before solving the puzzle and is separate from the normal socket-free unit tests.

Adapted for Rust from the public [HoneyBBQ TypeScript library](https://github.com/HoneyBBQ/teamspeak-js/tree/bbf22d8bc5323c33399cc71fb2e076588b757323) at commit `bbf22d8bc5323c33399cc71fb2e076588b757323` (1.0.0-beta.33). Reference files include [packet layout](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/packet.ts#L51-L69), [transport](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/handler.ts#L281-L295), [test peer](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/fake-server.ts#L86-L89) and the handshake files above. Changes include explicit mobile metadata, a caller-owned clock, one approved endpoint and termination before identity use.

Retain the [HoneyBBQ MIT notice](../third-party/HoneyBBQ/LICENSE) with this adaptation and include it in distribution notices. The upstream [derived declarations](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/THIRD_PARTY_NOTICES.md) and bundled version signatures are excluded. No desktop code, binaries, JS runtime or vendor credentials are imported.
