# Untrusted Init1 expansion

The [offline handoff](../crates/session/src/transport/init1/response/expansion.rs) accepts one complete, deframed `initivexpand2` command after [step 4](init1.md). Success means only that the bytes fit the parser and the caller supplied the expected scope. It gives no evidence of server identity, license validity, key possession or login. This stage has no socket, identity access, cryptography or outbound message.

## Connection ownership

1. Call `response.first(active, endpoint)` before handing off. The existing exact step-3 replay path remains available until handoff. Issuance alone cannot confirm that the packet reached a server.
2. On the serialized owner loop, discard unrelated callbacks before consuming the response. Pass `response.into_expansion(active, source, command)` the original callback attempt while it is still active, the actual source address and port, and the complete command bytes. Never retag a callback, trim a command, truncate input or pass a UDP datagram. Every outcome consumes the response.
3. Keep the returned value local with `let untrusted = response.into_expansion(active, source, command)?;`. Borrow with `let inputs = untrusted.inputs(active, endpoint)?;`. The borrow rechecks the original attempt, endpoint and monotonic deadline. The original clock moves with the handoff. Enforce `untrusted.deadline_ms()` during subsequent work and drop the handoff on cancellation or connection change. Neither the handoff nor its inputs implement `Debug`. Keep bytes out of logs.
4. `inputs.alpha` holds the exact ten local bytes used in step 4. A server field named `alpha` cannot replace them. The remaining fields are untrusted binary data.

An unissued or already retired response gives `InvalidState`. A changed server or epoch gives `Stale`, and a changed source gives `Endpoint`. Reaching the original deadline before or after parsing gives `Timeout`, including when parsing fails. Other syntax or limit failures give `Protocol`.

## Accepted syntax and local limits

The input budget is 16 KiB including escapes, with at most 32 fields. Require UTF-8, the exact command name and one ASCII space before each `key=value` pair. Keys match `[a-z][a-z0-9_]*` and must be unique across all fields. Split on the first equals sign. Reject raw pipes, control characters, extra whitespace and unknown or incomplete escapes. Allow one standalone extension name before a following field as an empty extension. Reject standalone required names, a repeated command name, duplicate keys and trailing flags. Allow `\/`, `\\`, `\s` and `\p` in values. Discard syntactically valid extensions, including empty extension values.

Require the following fields once each in any order. They use standard Base64 with canonical padding and zero unused bits. A slash may be literal or escaped as `\/`. No other escape produces a Base64 character.

| Field | Borrowed input | Decoded length | Intended use |
| --- | --- | --- | --- |
| `l` | `license` | 1–4096 bytes | Binary license |
| `omega` | `omega` | 1–512 bytes | Claimed server public key |
| `proof` | `proof` | 1–512 bytes | Claimed signature over the license |
| `beta` | `beta` | Exactly 54 bytes | Input for eventual shared secret establishment |

## Evidence and open questions

The field meanings and beta width follow the coordinator's inspection of HoneyBBQ [handshake.ts](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake.ts) and [handshake/crypt-init2.ts](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/handshake/crypt-init2.ts) at `bbf22d8bc5323c33399cc71fb2e076588b757323`. Retain the [MIT notice](../third-party/HoneyBBQ/LICENSE). The Rust parser uses local allocation limits and a conservative command grammar. Peer compatibility with these limits, escapes, padding and ignored extensions remains unproven.

The [synthetic tests](../crates/session/src/transport/init1/response/tests/handoff.rs) cover the step-4 transition, replay, alpha retention, scope, time, field limits and malformed commands. They use invented bytes. UDP framing, completeness, ordering, key and license validation, signature verification, key establishment, trust policy and interoperability with TS3 or TS6 remain separate work. Never authorize client proof or identity disclosure from this result.

```powershell
cargo test --offline --locked -p ts6-session --lib -j2 transport::init1::
cargo test --offline --locked -p ts6-session --doc -j2 into_expansion
cargo clippy --offline --locked -p ts6-session --lib -j2 -- -D warnings -D clippy::unwrap_used
cargo clippy --offline --locked -p ts6-session --lib --tests -j2 -- -D warnings
```
