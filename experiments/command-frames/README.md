# Command frames for issue #10

This nonshipping Rust experiment lives in its own Cargo workspace with publishing
disabled. It has two independent entry points and no sockets or handshake.
The caller selects the phase before processing any packet. Never try one path
after the other fails.

## Before establishment

Use [`opening::OpeningReceiver`](opening.rs) once for the first server Command
after issuing Init1 step 4. Supply the known first packet ID and two explicit
16-byte public placeholders (AES-128 key and nonce). Both stay fixed across
all fragments. There is no packet-ID XOR, generation derivation, default
material or outbound operation in this mode.

**Anyone can read, forge or replay these bytes.** A matching EAX tag conveys
no authenticity. Never use this result to identify a peer, establish trust,
release client identity or authorize a response. Keep it out of logs.

- Pass whole server datagrams to `receive` from the same live attempt and source.
  Each must be 12–500 bytes including the eight-byte tag, three-byte header
  (big-endian packet ID and flagged type, all three bytes as AAD) and 1–489
  ciphertext bytes. Only modern Command (`0x20 | 2`) is supported. Use `0x22`
  alone or `0x32` first, zero or more `0x22` interiors and `0x32` last.
  Compression and all other flags or types are unsupported.
- IDs advance in order modulo 65,536. An unexpected ID or bad tag on an
  otherwise supported next packet leaves the prefix intact. There is no queue.
  `Pending` consumes a fragment. The receiver retains up to 34 exact datagrams
  for comparison. An identical repeat of any accepted packet returns
  `Retransmission`, even after delivery. A changed copy closes the receiver.
- The decoded command can occupy at most 16 KiB including escapes, across
  34 packets at most (16 KiB divided by 489, rounded up). A non-final packet
  must leave room for another packet and at least one more byte. Invalid
  lengths, unsupported headers at the expected ID, budget violations and
  malformed envelopes discard the assembly and permanently close the receiver.
- Only `Complete(UntrustedCommand)` exposes bytes, once. The envelope requires
  one UTF-8 `initivexpand2` record with space-separated `key=value` fields.
  Raw pipes, controls and extra whitespace are rejected. After the opening
  name, a continuation starting with a possible command name
  (`[a-z][a-z0-9_]*` followed by a space) is ambiguous and rejected, even if
  the name spans packets. The exception is a suffix that completes exactly
  72 unpadded Base64 characters of the mandatory 54-byte beta, counting an
  escaped slash once. Its prefix alone cannot be a complete expansion.
  Variable-length fields can still lose a legitimate suffix. Missing
  boundaries that produce indistinguishable field data cannot be detected.
  Pass `as_bytes()` unchanged to the separate [expansion handoff](../../docs/init-expansion.md)
  for scope, deadline, field, escape and decoding checks before peer proof.
- Keep the original absolute deadline and bound retries. On cancellation,
  timeout, truncation or a source or attempt change, discard the receiver.
  `finish(self)` reports `Incomplete` if nothing was delivered, including an
  empty input. Never reset a prefix or start another receiver mid-stream.
  **ACK handling is outstanding.** No ACK is generated for accepted or
  retransmitted packets. Delivery under loss and live peer behavior are unverified.

## Established session contract

`CommandFrames` seals and reassembles regular, modern, uncompressed Commands
after key establishment. Each opaque command must fit in 1–65,536 bytes and at
most 135 datagrams (64 KiB divided by 487, rounded up). These are local safety
limits. Each datagram carries at least one payload byte.

Create one `CommandFrames` per fresh session IV. Supply the private 64-byte IV in
a `Zeroizing` buffer, the assigned client ID, and the first unused generation and
packet ID for each direction, inbound first. There are no default positions.
Both positions must be known command boundaries. **Never start mid-stream.**
A middle fragment looks like a standalone command, and the two ends carry the
same flag. The caller must prevent duplicate construction or rollback with the
same IV. The experiment cannot detect copies or reuse across instances or restarts.

- `seal_command` checks the full length and remaining positions before encrypting.
  It returns all datagrams in send order. `seal` remains available for a single
  command of up to 487 bytes. Both use the same outbound cursor. Length and
  preflight exhaustion errors consume nothing. Encryption failure returns no
  packets and permanently closes the outbound cursor.
- Send the whole batch in order. Retain the exact datagrams for retransmission.
  Never reseal to retry, interleave commands, skip a lost fragment or roll back
  the cursor. If the batch cannot be completed, abandon the session.
- Pass each server Command datagram to `receive`. `Ok(None)` consumes an
  authenticated fragment. `Ok(Some(plaintext))` delivers one complete command.
  The single-packet `open` rejects a boundary without consuming it and returns
  `AssemblyPending` while a prefix is buffered. Use `receive` for the entire
  sequence, including the final packet.
- Both cursors advance independently per packet. ID 65535 rolls to zero with a
  checked generation increment. The final position at generation `u32::MAX` and
  ID 65535 can complete a command once, then that direction stays exhausted.

### Loss and incomplete input

Gaps, duplicates, invalid tags and malformed unauthenticated input leave the
expected position and any prefix intact. There is no reorder queue or generation
search. Retry the missing datagram and then present later datagrams in order.
Only an authenticated packet at the expected position can trigger `SessionFailed`.
An unsupported header, empty payload, exceeded assembly limit or insufficient
room for an end marker then clears the prefix and IV and closes both directions.
Drop the session and establish a fresh IV.

The caller must enforce an absolute assembly deadline and bound retries.
On timeout, cancellation, end of input or ambiguous truncation, drop the session
or call `finish(self)`, which consumes it and reports `IncompleteCommand` for an
unfinished prefix. Never clear a prefix and continue. There is no total length
or per-command identifier on the wire. If a peer silently omits the end marker
and continues with consecutive IDs, framing alone cannot detect that omission.

Session state, datagrams and plaintext have no `Debug` implementation. Errors
carry no input bytes. The IV, derived key and nonce buffers, datagrams, decrypted
fragments, assembly and delivered payload use zeroizing storage. The assembly
reserves its full capacity before copying plaintext to avoid reallocations.
The digest output is cleared after splitting. This does
not guarantee erasure of compiler copies, library internals or caller buffers.

## Established wire assumptions

Integers are big-endian. The entire datagram is limited to 500 bytes and consists
of an eight-byte EAX tag, the clear header authenticated as associated data, and
ciphertext in that order.

| Direction | Derivation byte | Header | Payload bytes |
| --- | --- | --- | --- |
| Server to client | `0x30` | packet ID (u16), flagged type | 1–489 |
| Client to server | `0x31` | packet ID (u16), client ID (u16), flagged type | 1–487 |

Use `0x22` for a single packet and for interior fragments. Only the first and
last packets of a fragmented command set `0x10`, giving `0x32`. Each packet
authenticates its own complete header. All other flag combinations, including
compression, are unsupported. There is no decompressor.

Hash the direction byte, unflagged packet type `0x02`, generation (u32) and IV
in sequence with SHA-256. XOR the two packet ID bytes into the first two bytes
of the first 16 digest bytes to form the AES-128 key. The last 16 digest bytes
are the nonce.

## Evidence and limits

The coordinator checked both the public pre-key mode and established framing against HoneyBBQ
[`@honeybbq/teamspeak` at `bbf22d8bc5323c33399cc71fb2e076588b757323`](https://github.com/HoneyBBQ/teamspeak-js/tree/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client)
in `crypto/crypt.ts`, `crypto/eax.ts`, `transport/packet.ts` and
`transport/handler.ts`. See the [MIT notice](../../third-party/HoneyBBQ/LICENSE).
The Rust implementation uses the supplied protocol description and RustCrypto.
All 20 registry versions and checksums in the offline lock match the
[dependency inventory](../../docs/protocol-dependencies.csv). Distribution
and integration remain outside this experiment.

The fixed test vectors were calculated separately offline with Node's built-in
crypto primitives. The calculation used AES-CBC for CMAC and AES-CTR
for the payload. EAX uses CMAC over a 16-byte domain block ending in 0, 1 or 2
followed by the nonce, header or ciphertext respectively. The nonce MAC starts
CTR. The first eight bytes of the XOR of the three MACs form the tag.
The [opening vectors](opening/tests.rs) use synthetic key bytes 0 through 15 and
nonce bytes 16 through 31. They frame ASCII `initivexpand2 l=AQ==` at ID
`0x1234` and split it after `initivexp` across IDs 65535 and 0. The field
is a framing fixture only. Established vectors additionally use SHA-256.
The synthetic IV is the byte sequence 0 through 63. The first pair uses generation
`0x01020304`, packet ID `0x1234`, client ID `0x5678` and ASCII
`synthetic command`. Fragment tests use the lab's existing cipher with synthetic
headers and payloads, including a 4,096-byte command crossing ID rollover in
both directions. Tests need only Cargo and cached dependencies.

Run from this directory with the registry packages available locally.

```sh
cargo fmt --all -- --check
cargo test --offline --locked -j2
cargo clippy --offline --locked --all-targets -j2 -- -D warnings
```

These synthetic checks establish no peer identity, authorization, handshake
correctness or live interoperability. There is no field decoder, ACK handling,
loss recovery, rate limiting or session lifecycle integration.
