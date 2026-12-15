# Encrypted Command frames for issue #10

This nonshipping Rust experiment lives in its own Cargo workspace with publishing
disabled. It handles a single regular, modern, uncompressed, unfragmented Command
per datagram after key establishment. It has no sockets or handshake. It treats
the payload as opaque and assumes a command has at least one byte.

## Session contract

Create one `CommandFrames` per fresh session IV. Supply the private 64-byte IV in
a `Zeroizing` buffer, the assigned client ID, and the first unused generation and
packet ID for each direction, inbound first. There are no default positions.
The caller must prevent duplicate construction or rollback with the same IV.
The experiment cannot detect copies or reuse across instances or restarts.

- `seal` assigns the next outbound ID. Retain the resulting datagram if the same
  bytes are needed again. Length errors consume nothing. An encryption error
  permanently closes the outbound cursor.
- `open` checks the exact type and expected inbound ID before trying EAX.
  Authentication failure releases no plaintext and leaves the position available
  for a valid packet. A successful open consumes that position. Gaps and replays
  are rejected. There is no reordering window or generation search.
- Both cursors advance independently. ID 65535 rolls to zero with a checked
  generation increment. The final position at generation `u32::MAX` and ID
  65535 is usable once, then that direction remains exhausted.

Session state, datagrams and plaintext have no `Debug` implementation. Errors
carry no input bytes. The IV, derived key and nonce buffers and opened payload
use zeroizing storage. The digest output is cleared after splitting. This does
not guarantee erasure of compiler copies, library internals or caller buffers.

## Wire assumptions

Integers are big-endian. The entire datagram is limited to 500 bytes and consists
of an eight-byte EAX tag, the clear header authenticated as associated data, and
ciphertext in that order.

| Direction | Derivation byte | Header | Payload bytes |
| --- | --- | --- | --- |
| Server to client | `0x30` | packet ID (u16), `0x22` | 1–489 |
| Client to server | `0x31` | packet ID (u16), client ID (u16), `0x22` | 1–487 |

Hash the direction byte, unflagged packet type `0x02`, generation (u32) and IV
in sequence with SHA-256. XOR the two packet ID bytes into the first two bytes
of the first 16 digest bytes to form the AES-128 key. The last 16 digest bytes
are the nonce. Only the exact flagged type `0x22` is supported.

## Evidence and limits

The coordinator checked the wire behavior against HoneyBBQ
[`@honeybbq/teamspeak` at `bbf22d8bc5323c33399cc71fb2e076588b757323`](https://github.com/HoneyBBQ/teamspeak-js/tree/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client)
in `crypto/crypt.ts`, `crypto/eax.ts`, `transport/packet.ts` and
`transport/handler.ts`. See the [MIT notice](../../third-party/HoneyBBQ/LICENSE).
The Rust implementation uses the supplied protocol description and RustCrypto.
All 20 registry versions and checksums in the offline lock match the
[dependency inventory](../../docs/protocol-dependencies.csv). Distribution
and integration remain outside this experiment.

The fixed test vectors were calculated separately offline with Node's built-in
crypto primitives. The calculation used SHA-256, AES-CBC for CMAC and AES-CTR
for the payload. EAX uses CMAC over a 16-byte domain block ending in 0, 1 or 2
followed by the nonce, header or ciphertext respectively. The nonce MAC starts
CTR. The first eight bytes of the XOR of the three MACs form the tag.
The synthetic IV is the byte sequence 0 through 63. The first pair uses generation
`0x01020304`, packet ID `0x1234`, client ID `0x5678` and ASCII
`synthetic command`. Tests need only Cargo and cached dependencies.

Run from this directory with the registry packages available locally.

```sh
cargo fmt --all -- --check
cargo test --offline --locked -j2
cargo clippy --offline --locked --all-targets -j2 -- -D warnings
```

These synthetic checks establish no peer identity, authorization, handshake
correctness or live interoperability. There is no command parser, ACK handling,
loss recovery, rate limiting or session lifecycle integration.
