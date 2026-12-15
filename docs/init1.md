# Opening a connection before client identification

[Issue #10](https://github.com/auma91/ts6-mobile-client/issues/10) covers the full connection. The [Rust opening exchange](../crates/session/src/transport/init1.rs) handles the first two Init1 round trips. The caller can then solve the **unauthenticated challenge** and construct the step-4 datagram locally. The [loopback UDP driver](init-udp.md) also offers an explicit transition that sends step 4 on the original socket. Keep the live runtime disabled. A response, a solved puzzle, a well-formed build signature and a passing loopback run do not prove server identity or successful login.

## What runs

- The existing resolver yields a one-use preview. Only after the session driver approves it should the backend call `Resolver::begin_init1` in `Backend::acquire`. This consumes the approved address and original deadline. Use a clock clone backed by the same monotonic source.
- Give each connection its own exchange, socket and fresh OS-generated nonce. Send only the current datagram on that socket. Pass the original attempt and actual source of complete incoming datagrams to `receive`. Never truncate a larger packet to the expected size or retag callbacks across attempts.
- The exchange checks direction, step, packet size, address, attempt and nonce echo. Retries reuse the current packet and expire against the original setup deadline. A complete challenge closes the datagram exchange. Cancel by dropping the current operation and closing its socket.
- Step 4 encodes only a disposable public point and fresh alpha alongside the public puzzle fields and answer. Nothing here accesses a saved identity, computes an identity proof, submits a password, yields `AuthenticatedPeer`, or opens the microphone. The codec itself performs no socket I/O.

## Solving the public puzzle

1. When `Opening::receive` returns `Some(challenge)`, call `opening.into_puzzle(challenge)` once. The opening retains a copy of the accepted fields to check this handoff. A changed server, epoch or deadline fails with `Stale`, a changed address or port with `Endpoint`, and altered puzzle or opaque bytes with `Protocol`. An opening without an accepted challenge returns `InvalidState`.
2. Call [`Puzzle::poll(budget)`](../crates/session/src/transport/init1/puzzle.rs) on the serialized owner loop. A poll runs at most 64 squarings, further limited by the requested round count and remaining work. Zero budget can finish level zero. Otherwise it makes no progress. On `Pending`, yield and schedule another turn. There is no waker, thread or queued task. Dropping the puzzle cancels all remaining work.
3. The original monotonic clock and deadline apply at handoff and before and after each slice. A slice can run across the deadline, but reaching or passing it returns `Timeout` and discards the answer. The round cap bounds work per call, with no guarantee that the full puzzle fits the setup time. Every `Ready` is terminal. Further polls return `InvalidState`.
4. Success yields one opaque `SolvedChallenge<C>`. It owns the opening's clock, revision, accepted challenge, attempt, endpoint, deadline and 64-byte answer. The raw `into_parts()` helper is now restricted to solver tests.

The rule follows HoneyBBQ's [`solveRsaChallenge`](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/crypt.ts). Read `x` and `n` as unsigned 64-byte big-endian integers. Receipt rejects `n = 0` at every level and levels above 4,000,000 with `Protocol`. Start with `y = x`. Repeat `y = y² mod n` exactly `level` times. Return 64 bytes in big-endian order with leading zero padding. Level zero preserves every input byte even when `x >= n`.

The [fixed-width implementation](../crates/session/src/transport/init1/puzzle/arithmetic.rs) uses eight 64-bit words, a double-width product and normalized long division for both odd and even moduli. Its timing depends on the public inputs. Never use it with secrets or for identity operations.

## Constructing step 4 offline

The [response codec](../crates/session/src/transport/init1/response.rs) has no production provider. An external `DisposableProvider::fresh(&mut self) -> Option<DisposablePublic>` must securely generate and validate a fresh disposable P-256 public point for each connection and supply ten independent fresh random bytes. Use `DisposablePublic::new(x, y, alpha)` with two unsigned big-endian 32-byte coordinates and a 10-byte alpha. Never supply a saved identity, private material or reused values. The codec enforces widths only. Return `None` if generation or validation fails.

1. Call `solved.into_response(active_attempt, approved_endpoint, &mut provider)` once. It consumes the solution on success or failure. A different server or epoch gives `Stale`, a different address or port gives `Endpoint`. The original clock is checked before and after generation and after encoding. Provider failure within budget gives `InvalidState`.
2. Call `response.first(active_attempt, approved_endpoint)` to borrow the original destination and packet once. The same scope checks apply. Another successful borrow requires a repeated server challenge. There is no timer-based step-4 retry.
3. Pass the original callback attempt, actual source and complete datagram to `response.replay(attempt, source, datagram)`. After first use, only an exact repeat of the entire step-3 datagram from this attempt and endpoint yields the cached destination and bytes. All other packets yield `Ok(None)` without changing state. No replay invokes the provider or extends the deadline.
4. Both borrows check the original deadline. Reaching it returns `Timeout` and retires the response. Later calls return `InvalidState`. Drop the current object when the connection changes or setup is cancelled. Keep packet bytes out of diagnostics and queues. The owner must preserve callback provenance and discard expired borrows.

The packet starts with the 13-byte client header, original big-endian revision and byte `04`. It echoes all 232 challenge bytes in order, followed by the fixed-width answer and the ASCII command `clientinitiv alpha=<alpha> omega=<omega> ot=1 ip=`. Both values use standard padded Base64 with each slash escaped as `\/`. Omega is a DER sequence containing a BIT STRING with contents `07 00`, INTEGER 32 and the X and Y INTEGERs. The encoder strips redundant leading zeros and prefixes zero when the high bit would indicate a negative value. There is no caller-supplied command text.

## Why login is still open

HoneyBBQ's [opening handshake](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/crypt-handshake.ts#L135-L190) and [public point encoding](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/identity.ts) define the step-4 wire layout. Its [client initialization](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake.ts#L105-L141) has a desktop default. The user identity represents a person on the server. The signed version identifies the client build.

The Rust client requires an explicit build descriptor with a platform, version, nonzero wire revision and a structurally valid signature. It uses only the revision in the opening datagrams. The caller must independently verify the origin, rights and authenticity of build metadata. Tests use invented bytes with no standing outside the fixtures.

A regular descriptor must match the executable target, even on loopback. A Windows build uses `ClientPlatform::Windows`. Unsupported targets have no default. A mismatch consumes the one-use resolver approval and fails before the first datagram. Only tests and the explicit `fixtures` feature expose `ClientBuild::loopback_fixture`. This constructor confines invented mobile descriptors to loopback. Discard fixture data when the test ends.

Before live use, establish a truthful authorized build for the actual host and a reviewed way to check the peer before disclosing a saved identity or proof. Verify credential handling separately. Preserve destination approval, trust and consent gates. Verify step-4 acceptance, key establishment and authenticated session framing against the [protocol requirements](protocol-provenance.md). Do not infer TS6 capabilities from a shared setup sequence.

## Verification and provenance

```powershell
cargo test --locked --offline -p ts6-session --lib init1 -j 3
cargo clippy --locked --offline -p ts6-session --lib -j 3 -- -D warnings -D clippy::unwrap_used
cargo run --offline --locked -p ts6-session --release --features fixtures --example init1_loopback
```

The [socket-free puzzle tests](../crates/session/src/transport/init1/puzzle_tests.rs) use synthetic inputs. For positive levels the independent Python oracle is `pow(int.from_bytes(x, "big"), 1 << level, int.from_bytes(n, "big")).to_bytes(64, "big")`. The vectors cover full-width odd and even divisors and shorter significant lengths. Level zero has a separate unreduced test.

The [step-4 tests](../crates/session/src/transport/init1/response/tests.rs) use an invented point and alpha. They check the complete wire image from opening through solution, DER sign and length boundaries, Base64 padding, provider failure, deadline expiry, cancellation and exact replay. They exercise serialization only. They provide no evidence of point validity, entropy or peer acceptance.

The [example](../crates/session/examples/init1_loopback.rs) uses only IPv4 loopback with two temporary UDP sockets, an invented mobile build and a synthetic peer. It accepts no destinations or secrets. It checks 30 exchanges through step 4 and its exact replay, including the full response bytes and continuity of the original socket. It runs separately from the socket-free unit tests.

Adapted for Rust from the public [HoneyBBQ TypeScript library](https://github.com/HoneyBBQ/teamspeak-js/tree/bbf22d8bc5323c33399cc71fb2e076588b757323) at commit `bbf22d8bc5323c33399cc71fb2e076588b757323` (1.0.0-beta.33). Reference files include [packet layout](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/packet.ts#L51-L69), [transport](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/handler.ts#L281-L295), [test peer](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/fake-server.ts#L86-L89) and the handshake files above. Changes include explicit mobile metadata, a caller-owned clock, one approved endpoint and termination before identity use.

Retain the [HoneyBBQ MIT notice](../third-party/HoneyBBQ/LICENSE) with this adaptation and include it in distribution notices. The upstream [derived declarations](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/THIRD_PARTY_NOTICES.md) and bundled version signatures are excluded. No desktop code, binaries, JS runtime or vendor credentials are imported.
