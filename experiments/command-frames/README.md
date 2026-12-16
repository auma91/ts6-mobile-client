# Command frames for issue #10

This nonshipping Rust experiment lives in its own Cargo workspace with publishing
disabled. It has separate opening and established phases and no sockets or handshake.
The caller selects the phase before processing any packet. Never try one path
after the other fails.

## Disposable proof transition

After an acknowledged opening, carry its first unused inbound Command
and outbound ACK positions across agreement. [clientek](clientek.rs)
frames the original owner's self-verified disposable proof at provisional
client 0, Command 1 with public placeholders. Anyone can read this packet.
After one authorized write, [after_clientek](acks.rs) requires server ACK 0
for Command 1 under the fresh session IV. New outbound commands start
at 2 and inbound ACKs at 1. Discard the attempt on any mismatch. This
does not authorize credential use or replace peer verification.

## Before establishment

Use [`opening::OpeningReceiver`](opening.rs) for receive-only framing or
`opening::OpeningWithAcks` for the same receiver with packet acknowledgements.
Choose once for the first server Command after issuing Init1 step 4. Supply the
known first Command ID and two explicit 16-byte public dummy values (AES-128
key and nonce). Both stay fixed across all fragments and ACKs. There is no
packet-ID XOR, generation derivation or default material in this mode.

**Anyone can read, forge or replay these bytes.** A matching EAX tag conveys
no authenticity. Never use this result to identify a peer, establish trust,
release client identity or authorize an application response. Keep it out of logs.

- Pass whole server datagrams to `receive` from the same live attempt and source.
  Each must be 12–500 bytes including the eight-byte tag, three-byte header
  (big-endian packet ID and flagged type, all three bytes as AAD) and 1–489
  ciphertext bytes. For modern Command use `0x22`
  alone or `0x32` first, zero or more `0x22` interiors and `0x32` last.
  The base form uses `0x02` and `0x12` respectively. Keep one form for the whole
  command. Compression and all other flags or types are unsupported.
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
  One interior empty extension may omit its equals sign. The expansion parser
  checks duplicates and requires all four security fields with their values.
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

### Optional pre-key ACKs

`OpeningWithAcks::new` takes the first server Command ID, first unused client
ACK ID, client ID, dummy key and dummy nonce in that order. The caller owns the
attempt and supplies all three IDs independently. Never pass session secrets.

- `receive` returns an event and a borrowed ACK datagram together. Send its
  exact bytes promptly to the original endpoint before processing more input.
  The lab sends nothing itself. Abandon the attempt if sending fails.
- Each newly accepted packet (`Pending` or `Complete`) consumes one ACK ID
  modulo 65,536, independent of Command rollover. The 15 wire bytes are the
  eight-byte EAX tag, five clear bytes of AAD (big-endian u16 ACK ID,
  big-endian u16 client ID and type `0x06` without NewProtocol), then two
  ciphertext bytes. The only plaintext is the accepted Command packet ID
  as a big-endian u16. No caller-supplied payload can be sealed.
- An ACK records packet acceptance only. The receiver checks the available
  envelope prefix on every fragment, allowing an unfinished name, field or
  UTF-8 value. A later fragment can still invalidate the command. No error
  returns an ACK. A gap or bad tag at the next ID consumes no ACK ID.
  A conflict or terminal failure discards the cache.
- The receiver caches at most 34 ACKs (510 wire bytes). An exact retry returns
  `Retransmission` and the original ACK without advancing either counter or
  delivering another command. Keep the receiver available for a lost final
  ACK only within the original pre-key attempt, retry budget and deadline.
  Drop it on cancellation, expiry, endpoint change or transition to protected
  traffic. Never route protected packets here or fall back after a tag error.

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

### Optional established ACKs

Choose [`acks::CommandsWithAcks`](acks.rs) at establishment to give one owner
all four packet streams. Its constructor takes the fresh session IV, client ID,
then the first unused positions for inbound Command, outbound Command, inbound
ACK and outbound ACK, in that order. Each position has its own generation and
ID. Never reuse a session IV, guess positions, carry over a dummy key or retry
with the opening receiver. The wrapper keeps its `CommandFrames` private.

**An ACK covers one transport packet only.** It conveys no application
receipt, server admission, authorization or proof of identity. A later fragment
can still invalidate an assembly. Never infer success from an empty retry list.

- Pass server Commands to `receive`. Every accepted fragment returns a borrowed
  ACK with `Pending` or `Complete(Plaintext)`. Send those bytes promptly to the
  same endpoint. The last 135 accepted datagrams and their ACKs are cached in
  arrival order. An exact repeat returns `Retransmission` with the original ACK,
  even after delivery, without advancing a position or refreshing the entry.
  Changed copies, evicted packets, gaps and invalid input get no ACK.
- `seal_command` lends one ordered batch of up to 135 datagrams. Send all of
  them before processing input. A second batch is blocked until all fragments
  are acknowledged. `pending()` lends only the outstanding datagrams, with
  original bytes and order intact. Never reseal a retry.
- Pass server ACKs to `receive_ack`. Only the exact next ACK position with
  the correct header, size and session tag can advance. A `Matched(id)` removes
  just that Command packet. Targets may arrive in any order within the batch.
  A fresh ACK for an absent or already retired target yields `Unmatched` and
  consumes its ACK position so a replay cannot match a later send. Stale ACKs,
  including repeats, and forged or out-of-order ACKs remove nothing.
- Exhaustion never wraps the generation. The owner preflights enough positions
  for one inbound ACK per outgoing fragment. If an unmatched ACK makes the
  remaining batch impossible to acknowledge, or a server prefix leaves no
  ACK position for its end, the session fails. Terminal failure clears both
  windows. `finish(self)` also reports an outstanding batch as `AcksPending`.

This lab requires contiguous packet IDs within each stream. It never skips a
lost ACK or queues later packets. Recover a gap only by presenting the missing
packet and subsequent packets in order. A peer that responds to a retry with
a new ACK ID cannot repair that gap. The two-byte target carries no Command
generation. Replay protection relies on the ACK's own authenticated position
and one outstanding batch. A newly issued ACK for an ancient target cannot be
distinguished from a fresh ACK for a reused ID. Abandon the session on such
ambiguity, failed sends, expired deadlines, exhausted retry budgets or endpoint
changes. The caller bounds time and retries, including replies to duplicates.

### Bounded established I/O (#10 and #12)

Use [`established::Established`](established.rs) only **after independent peer
authentication**. Move a fresh, unused `CommandsWithAcks` into `new` with the
original `Binding` (session, epoch and complete numeric `SocketAddr`), an
absolute monotonic deadline and an exclusive nonblocking `Port`. An existing
outstanding batch is rejected. The caller must ensure fresh keys, positions
and a clean receive path. Opening traffic and candidate agreement cannot
establish these preconditions.

- Implement `Port::sample` with the current binding and monotonic `Duration`
  from the same origin as the deadline. Return `None` on cancellation or
  uncertainty. Pass the initiating binding to every call. Scope and time are
  checked around I/O and before releasing results. Cancellation cannot undo
  a completed write. Drop immediately on teardown, including between turns.
  Every error closes the owner. Reconnect requires a new epoch, port and
  fresh framing owner. There is no reset, phase fallback or request retry.
- `submit` seals one opaque batch without I/O. `Queued` means only that the
  owner holds it. `Busy` and `InvalidLength` queue nothing. After submission,
  call `step` on the serialized owner. Each turn attempts at most one receive
  and one send. Report the actual source and whole datagram length, allowing
  the 501-byte buffer to expose oversize input. Never trim input to 500 bytes.
- Schedule another turn after `Progress`, `Receipt` or `Command`. For
  `IdleUntil`, wake on readability, new work or the indicated absolute time.
  For `BlockedUntil`, suspend reads until that time. Cancellation always wins.
  Every accepted server fragment gets its ACK first. A blocked ACK retains
  at most one reply and any complete plaintext. Exact repeats within the
  framing cache get the original ACK without another delivery, up to 270
  duplicate replies total per owner.
- Input drains one datagram per turn before command writes. Only a receive
  returning `WouldBlock` permits a command write. The owner checks actual
  completed writes separately from sealed positions. An authenticated match
  for a still-unsent fragment closes the owner without releasing a receipt.
  `Receipt` reports a packet ID and whether the batch has drained. Only the
  application can correlate a separate `return_code` in a delivered command.
  Loss of that response leaves the application outcome uncertain.
- First sends follow wire order. Then the oldest outstanding packet is
  eligible for exact retransmission. Each packet has three write attempts
  spaced 250 ms apart, including `WouldBlock` and interrupted sends. A final
  successful Command write allows 250 ms for receipt. ACK writes stop on
  success. Short writes and other I/O errors are terminal. These are local
  lab limits. The original deadline also covers incomplete input, continuous
  inbound traffic that can starve sends, and blocked replies. No queue repairs
  gaps in either stream. The ACK target ambiguity above still applies.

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

Regular Command ACKs use the same directional headers with their own packet
ID and type `0x06` without flags. The only plaintext is the acknowledged
Command packet ID (u16). The complete ACK occupies 13 bytes from the server
or 15 bytes from the client.

Hash the direction byte, unflagged type (`0x02` for Command or `0x06` for ACK),
that type's generation (u32) and IV
in sequence with SHA-256. XOR the two packet ID bytes into the first two bytes
of the first 16 digest bytes to form the AES-128 key. The last 16 digest bytes
are the nonce.

## Evidence and limits

The coordinator checked both the public pre-key mode and established framing against HoneyBBQ
[`@honeybbq/teamspeak` at `bbf22d8bc5323c33399cc71fb2e076588b757323`](https://github.com/HoneyBBQ/teamspeak-js/tree/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client)
in `crypto/crypt.ts`, `crypto/eax.ts`, `transport/packet.ts` and
`transport/handler.ts`. The coordinator traced regular Command ACKs through
`#handleCommandWindowAndAck`, `#sendAck` and `applyProtocolFlags` in
[handler.ts](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/handler.ts)
and the type and header layout in
[packet.ts](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/packet.ts).
Exact cached retries and the strict in-order window are local lab choices.
See the [MIT notice](../../third-party/HoneyBBQ/LICENSE).
The Rust implementation uses the supplied protocol description and RustCrypto.
All 20 registry versions and checksums in the offline lock match the
[dependency inventory](../../docs/protocol-dependencies.csv). Distribution
and integration remain outside this experiment.

The original test vectors were calculated separately offline with Node's built-in
crypto primitives. The calculation used AES-CBC for CMAC and AES-CTR
for the payload. EAX uses CMAC over a 16-byte domain block ending in 0, 1 or 2
followed by the nonce, header or ciphertext respectively. The nonce MAC starts
CTR. The first eight bytes of the XOR of the three MACs form the tag.
The [opening vectors](opening/tests.rs) use synthetic key bytes 0 through 15 and
nonce bytes 16 through 31. They frame ASCII `initivexpand2 l=AQ==` at ID
`0x1234` and split it after `initivexp` across IDs 65535 and 0. The field
is a framing fixture only. The fixed ACK vectors use a separate offline
JavaScript AES-CMAC and CTR calculation checked against the single opening
vector. They use the same dummy values, client ID `0x5678` and ACK ID `0xabcd`
for Command `0x1234`. The three-fragment case starts at ACK ID 65535 and
Command ID 65534. Established vectors additionally use SHA-256.
The synthetic IV is the byte sequence 0 through 63. The first pair uses generation
`0x01020304`, packet ID `0x1234`, client ID `0x5678` and ASCII
`synthetic command`. Fragment tests use the lab's existing cipher with synthetic
headers and payloads, including a 4,096-byte command crossing ID rollover in
both directions. [Established ACK tests](ack_tests.rs) construct synthetic
wire images separately from the lab's derivation and header encoder using
the same RustCrypto primitives. Tests need only Cargo and cached dependencies.

Run from this directory with the registry packages available locally.

```sh
cargo fmt --all -- --check
cargo test --offline --locked -j2
cargo clippy --offline --locked --all-targets -j2 -- -D warnings
```

These synthetic checks establish no peer identity, authorization, handshake
correctness or live interoperability. The [I/O tests](established/tests.rs)
use a scripted port and clock. There is no field decoder, production socket
adapter, congestion control or application session integration.
