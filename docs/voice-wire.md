# Room speech payloads

`ts6_audio::wire` handles deframed room voice with the Opus Voice codec byte
`4`. Its reference is HoneyBBQ's TeamSpeak library at
`bbf22d8bc5323c33399cc71fb2e076588b757323`. The transmit layout follows
`sendVoicePacket`, the receive layout follows `#handleVoicePacket` and the
codec value follows `OpusVoice`. The Rust implementation uses the field
layout with synthetic vectors. [Transmit handler](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/handler.ts),
[receive handler](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.ts),
[codec enum](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/enums.ts),
[MIT license](../third-party/HoneyBBQ/LICENSE).

| Direction | Header fields in order | Body limit |
| --- | --- | --- |
| Client to server | Sequence (u16 big-endian), codec (u8) | 484 bytes |
| Server to client | Sequence (u16 big-endian), speaker slot (u16 big-endian), codec (u8) | 484 bytes |

The receive limit applies the same local speech ceiling as transmit. Total
deframed lengths are 3–487 bytes outbound and 5–489 bytes inbound. A
codec-4 header with an empty body is treated as a talk-burst end marker.
Lengths below the relevant header, oversized bodies, other codecs and
whispers are rejected. The Opus decoder validates the encoded bitstream.
Receive borrows the body. Transmit uses caller-provided or fixed stack space.
The packet code performs no heap allocation.

## Adapter contract

The transport authenticates and deframes the parent packet and supplies its
kind on receive. On transmit it supplies the ID of the parent that will
actually carry the payload. The embedded transmit sequence is that exact
16-bit ID, including at wraparound. Packet IDs, framing, encryption,
authentication and delivery remain transport responsibilities.

Build a `wire::Room` on the serialized session owner from live `Control`,
its `Roster` and the authenticated local slot and UID-derived member.
`Roster::snapshot` can reconcile Control history when refreshing this view.
Use one roster per admitted context. The returned scope binds the Control
cursor, room, roster sequence and local slot evidence. Attach the original
scope to a deframed packet before queuing it and preserve that scope until
handoff. A Control revision or roster observation retires the prior scope.
Missing membership, pending movement and deafen prevent admission.

The transport owns the authenticated slot-to-UID map and supplies evidence
from the same scope. Publish map changes with the corresponding roster
observation and withhold evidence while the map or roster is uncertain.
Keep old queued packets and old map entries tagged with their original
scope. At handoff the codec checks the packet scope, matching map scope and
slot, and the mapped stable member's current presence in the room. A zero
slot, the local slot and mappings to the local member are rejected.

`Room::transmit_next` runs the encoder through `CaptureSender::transmit_next`.
The existing gate admits only fresh PCM from the current capture token and
an open ring. The bridge checks ring liveness again after encoding and
hands the bytes to a synchronous send closure. The owner serializes send
with Control mutations. `Room::transmit_end` requires the original capture
token to remain authorized. Once mute or release closes the gate, the
worker suppresses an unsent marker. `encode_client_payload` is a
serialization function for pre-encoded speech.

Receive delivers a stable member ID, the wire sequence and either borrowed
Opus or an end marker. The receive worker owns decoder state, playout
indices and mixer lifetime. Use the stable member ID for the mixer and
retire affected decoder and playout state on scope or route loss. The
mixer expects a sequence that advances once per 20 ms of playout. A live
adapter must establish how wire gaps, end markers and burst restarts map to
that cadence before feeding wire sequences into it.

Synthetic tests cover layouts and limits, stale scope and mismatched
evidence, capture gates, and stable identity at the mixer boundary. The
Opus codec, packet transport and stock-peer interoperability still require
live verification.
