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
cursor, room, roster sequence and local slot evidence. A Control revision
or roster observation retires the prior scope. Missing membership, pending
movement and deafen prevent admission.

Before any queue, the transport must bind the original scope and
packet-specific authenticated provenance to the same parent packet. That
provenance includes its original room, UID-derived sender and speaker slot.
Supply it to `IncomingPacket::from_authenticated_parent` with the exact
deframed payload. The codec rejects missing evidence, a room inconsistent
with the original scope, and a slot inconsistent with the wire header.
The original evidence stays attached to the parsed packet through handoff.
A scope sampled during arrival or deframing, even with the current slot
map, cannot establish where a delayed packet was sent or who sent it.

The current authenticated slot-to-UID map is a separate check. Publish map
changes with the corresponding roster observation and withhold map evidence
while the map or roster is uncertain. At handoff the packet scope must
still be current. The map must agree with the original scope, slot and
stable sender and the roster must still place that sender in the room.
A replacement occupant cannot inherit speech from a reused slot even if
the old packet is stamped with the new scope. The codec rejects slot zero
and the local speaker.

The documented stock receive payload carries a sequence, speaker slot,
codec and body. That layout supplies no authenticated original room or
stable sender by itself. Stock receive therefore drops packets whenever
the adapter lacks separately verified packet provenance. Stock
interoperability remains unverified.

`Room::transmit_next` runs the encoder through `CaptureSender::transmit_next`.
The existing gate admits only fresh PCM from the current capture token and
an open ring. Use the same monotonic clock that timestamped capture. The
bridge retains the PCM timestamp, reads the clock immediately before and
after encoding, and drops the frame if a reading regresses or the age
exceeds 80 ms. It checks ring liveness again before handing bytes to a
synchronous send closure. The owner serializes send with Control mutations.
`Room::transmit_end` requires the original capture token to remain authorized.
Once mute or release closes the gate, the worker suppresses an unsent marker.
`encode_client_payload` is a serialization function for pre-encoded speech.

Receive delivers a stable member ID, the wire sequence and either borrowed
Opus or an end marker. The receive worker owns decoder state, playout
indices and mixer lifetime. Use the stable member ID for the mixer and
retire affected decoder and playout state on scope or route loss. The
mixer expects a sequence that advances once per 20 ms of playout. A live
adapter must establish how wire gaps, end markers and burst restarts map to
that cadence before feeding wire sequences into it.

Synthetic tests cover layouts and limits, delayed packets across a room
change and slot reuse, capture age across encoding, and stable identity at
the mixer boundary. The Opus codec and packet transport still require live
verification.
