# Opening a connection before client identification

[Issue #10](https://github.com/auma91/ts6-mobile-client/issues/10) covers the full connection. The [Rust opening exchange](../crates/session/src/transport/init1.rs) handles only the first two Init1 round trips. It ends on receipt of an **unauthenticated challenge**. Keep the live runtime disabled. A response, a well-formed build signature, and a passing loopback run do not prove server identity or successful login.

## What runs

- The existing resolver yields a one-use preview. Only after the session driver approves it should the backend call `Resolver::begin_init1` in `Backend::acquire`. This consumes the approved address and original deadline. Use a clock clone backed by the same monotonic source.
- Give each connection its own exchange, socket and fresh OS-generated nonce. Send only the current datagram on that socket. Pass the original attempt and actual source of complete incoming datagrams to `receive`. Never truncate a larger packet to the expected size or retag callbacks across attempts.
- The exchange checks direction, step, packet size, address, attempt and nonce echo. Retries reuse the current packet and expire against the original setup deadline. A challenge consumes the exchange. Cancel by dropping the exchange and closing its socket.
- Nothing here computes an identity proof, submits a password, responds with a client key, yields `AuthenticatedPeer`, or opens the microphone. The release library has no new dependencies or network side effects.

## Why login is still open

HoneyBBQ's [opening handshake](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/crypt-handshake.ts#L135-L190) uses a client public key in a later step. Its [client initialization](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake.ts#L105-L141) has a desktop default. These are separate concerns. The user identity represents a person on the server. The signed version identifies the client build.

The mobile port requires an explicit build descriptor with a platform, version, nonzero wire revision and a structurally valid signature. It uses only the revision in the opening datagrams. The caller must independently verify the origin, rights and authenticity of build metadata. Tests use invented bytes with no standing outside the fixtures.

Before live use, establish a truthful authorized mobile build and a reviewed way to check the peer before disclosing a saved identity or proof. Verify credential handling separately. Resolve challenge handling, key establishment and authenticated session framing against the [protocol requirements](protocol-provenance.md). Do not infer TS6 capabilities from a shared setup sequence.

## Verification and provenance

```powershell
cargo test --offline --locked -p ts6-session --lib init1
cargo run --offline --locked -p ts6-session --release --example init1_loopback
```

The [example](../crates/session/examples/init1_loopback.rs) uses only IPv4 loopback with two temporary UDP sockets, an invented mobile build and a synthetic peer. It accepts no destinations or secrets. It checks 30 exchanges, including the client headers, nonce echo, returned challenge and absence of a later send. It is separate from the normal socket-free unit tests.

Adapted for Rust from the public [HoneyBBQ TypeScript library](https://github.com/HoneyBBQ/teamspeak-js/tree/bbf22d8bc5323c33399cc71fb2e076588b757323) at commit `bbf22d8bc5323c33399cc71fb2e076588b757323` (1.0.0-beta.33), as pinned by [Soundstage](https://github.com/bderkhan/soundstage-ts6/blob/c9216c6a15267878515ff2d41d02222500177930/package-lock.json#L328-L331). Reference files include [packet layout](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/packet.ts#L51-L69), [transport](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/handler.ts#L281-L295), [test peer](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/fake-server.ts#L86-L89) and the handshake files above. Changes include explicit mobile metadata, a caller-owned clock, one approved endpoint and termination before identity use.

Retain the [HoneyBBQ MIT notice](../third-party/HoneyBBQ/LICENSE) with this adaptation and include it in distribution notices. The upstream [derived declarations](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/THIRD_PARTY_NOTICES.md) and bundled version signatures are excluded. No desktop code, binaries, JS runtime or vendor credentials are imported.
