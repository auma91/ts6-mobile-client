# Client initialization after peer verification

Issue #10 adds a socket-free `clientinit` serializer for a backend whose identity exchange has completed on the same trusted connection. After `Driver::take_verified_peer`, call `peer.take_client_init_binding()` on the mutable evidence for the pending connection. A second call returns `None`. Keep the first binding, then move the original peer evidence into `Store::connection_keys`. Keep the binding with that connection and discard it on cancellation or failed authentication. [Issue #10](https://github.com/auma91/ts6-mobile-client/issues/10)

In `Backend::authenticate`, pass the matching borrowed `Authentication` and supply `(binding, current_setup)` to `encode`. On every callback, sample the active context, setup token, peer fingerprint, address and port together as `LiveSetup`. Return `None` if the route is uncertain or cancelled. A connection can lose trust even when the address stays the same. The driver retains the verified peer address and port in the one-use binding. The encoder checks the full context, setup token and [host platform](init1.md) against that evidence before invoking the caller's policy and consumes the binding on every result. The policy must check the current setup, including peer fingerprint and connection phase, and approve the exact `ClientBuild` and app-specific treatment of the supplied opaque hardware identifier. The serializer rechecks all five values before and after policy approval, after requesting input tied to the authenticated identity and immediately before handing the command to the consumer. The consumer borrows the command synchronously. Keep the values and the command out of diagnostics and storage.

The command carries the build's version and host platform with a standard padded base64 signature, plus the caller's nickname, key offset and optional default channel, metadata and phonetic nickname. The server password field is empty unless the caller supplies an already transformed value in the padded base64 form of a 20-byte digest. Format checks establish shape only. The default channel password and token fields are always empty. For muted join, keep capture closed and advertise inactive input hardware. Playback availability comes from the actual route. The serializer escapes spaces, pipes, slashes and backslashes using TeamSpeak command syntax and rejects control characters. Local UTF-8 budgets are 256 bytes per text field, 1,024 for metadata and 4,096 for the complete escaped command.

Live login still requires external authorization for truthful host version, platform and signature metadata and an app-specific hardware identifier treatment. An authorized stock-peer test must verify server acceptance. The owner must also clear peer trust before identity disclosure, authenticated framing and transport integration. Synthetic inputs exercise the serialization boundary and carry no standing outside those tests. [Protocol and redistribution requirements](protocol-provenance.md)

## Windows experiment

The [password adapter](../experiments/connection/login/credential.rs)
requests one owned password only inside the authorized login callback.
Return no value on failure. Empty or oversized input fails closed. For
TeamSpeak compatibility it hashes the exact UTF-8 bytes with SHA-1 and
uses standard padded Base64. Treat the result as a credential. Never log
the input, digest, encoded field or command. The adapter clears its owned
input and output buffers on drop. The existing command serializer uses
ordinary string storage, so this makes no process-wide erasure guarantee.
A passwordless server uses the existing explicit no-password path.

The [quiet exit regression](../experiments/connection/login/tests/quiet_exit.rs)
keeps the original encrypted session through admission, observed self mute
and acknowledged quit without requiring a complete member view or enabling
outgoing chat. It does not establish live slot release.

## Verification and provenance

`cargo test --offline --locked -j 2 -p ts6-session --lib transport::client_init::tests` checks the exact command bytes, escaping, limits, stale evidence and disclosure order with synthetic data. `cargo test --offline --locked -j 2 -p ts6-store --test identity_trust driver::client_init` checks that a pin mismatch reaches neither the backend nor the input provider and that a fresh pinned setup can serialize from the backend using the public API. `cargo clippy --offline --locked -j 2 -p ts6-session --lib -- -D warnings -D clippy::unwrap_used` checks the production library.

Adapted from HoneyBBQ's MIT-licensed `buildClientInitCommand` at commit `bbf22d8bc5323c33399cc71fb2e076588b757323`. The adaptation uses explicit mobile input and a caller-controlled authorization gate. Retain the HoneyBBQ MIT notice in distributions. [Pinned source](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake.ts#L105-L141) · [MIT notice, copyright 2026 BBQ](../third-party/HoneyBBQ/LICENSE)
