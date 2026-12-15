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

## Receive playout

`wire::playout::Playout` accepts the mapped output of `Room::receive` and
owns the encoded reorder window and PCM `Mixer`. A caller-supplied
`Decoder` validates each admitted Opus packet and writes into a fixed
960-sample buffer. Only a successful report of exactly 960 samples admits
PCM. This contract represents one 20 ms, 48 kHz mono frame per audio packet.
The decoder validates duration and format, bounds its work per packet and
starts with empty state for each member. The worker calls reset before
reusing decoder state after loss, decode failure, burst replacement or
cancellation.

Before using this bridge, verify that a burst's 16-bit sequence advances
once per audio frame position and that an end marker uses the following
sequence. The adapter supplies the authenticated burst generation and
exact first sequence for each packet, plus the local receive route ID
assigned before queuing. The first sequence stays fixed within the burst.
The offset from that sequence uses wrapping subtraction, so a burst can
cross wire zero. A generation must advance for each verified start
and before sequence positions repeat. The final offset is reserved for an
end marker. A timeout, an out-of-window sequence or a jump to a lower
sequence cannot establish a restart. Withhold packets when the transport
lacks packet-specific evidence for the burst or cannot establish the
sequence mapping. This applies in particular if parent packet IDs include
gaps unrelated to lost 20 ms speech. Stock interoperability still requires
verification of these assumptions and original packet provenance.

The first admissible position on a route anchors the burst to the mixer's
cadence with the existing 40 ms jitter delay. This can be a position
mid-burst. Before the first tick, up to two preceding positions can move
the start back in sequence within the eight-position window while keeping
the first deadline. Positions from a retired route are excluded from that
reorder range. After the first tick the timeline advances once per tick.
The worker drops late, duplicate and out-of-window packets before decode.
On each tick it decodes at most one packet per speaker in sequence.
Gaps bounded by later audio
or an in-window end marker use the mixer's existing one-frame half-amplitude
concealment, then silence. Even a late marker closes the sequence range.
The marker itself produces no PCM or concealment tick. An unknown tail
stops at the last evidenced position. A stalled worker skips elapsed ticks
and discards old encoded frames. Verified evidence of a newer generation retires the old
decoder and any still-buffered frames from that burst. Conflicting evidence
for a generation retires that generation.

On the serialized session owner, call `Playout::sync` with the current
`Room` and a fresh route ID on route replacement. Synchronize immediately
on any Control or roster change and pass `None` when admission is lost,
including on deafen, pending movement or disconnect. Assign increasing IDs
to new playback routes. Publish slot-to-member changes with
a fresh roster observation before receiving or mixing again. The bridge
checks the authenticated slot map on each packet and suspends playback
on a conflicting slot/member association until the scope changes. Mixer
slots use stable member IDs. Route replacement discards decoder state,
queued frames and the old timing anchor. Up to 16 speaker associations
retain the latest verified generation, any end marker or invalidation,
and a position floor for the same authenticated scope, including across
`sync(None)` and reactivation. Older generations and positions at or
before the highest observed audio or elapsed tick on the retired route
cannot reenter playout. A different authenticated scope starts with a
fresh set of associations. Use the same monotonic millisecond clock for
sync, receive admission and mix ticks.

The host queues mixed PCM through the current `PlaybackWriter` on the
same serialized owner. Stop the old writer when its route or scope is
revoked, including member changes that retire the roster scope and
`SlotConflict` errors. This also discards audio queued in the playback ring or partially
consumed by its callback. Create a fresh route and quiesce the retired
device callback as required by the playback contract. The host handles
audio already submitted to the native device. Packet buffering, decoder
calls, mixer setup and route teardown stay off the real-time callback.

## Native Rust session

With `native-audio`, `Session::room_scope` reads the current Control and
roster under the session lock using the authenticated `LocalSlot`. Keep that
scope with the original work. `Session::transmit_room_next` revalidates it and
runs `Room::transmit_next` with the original `CaptureSender`, its clock, the
caller-provided Opus encoder and the reserved parent ID. The encoder and send
closure run under the same lock as mute, placement, reconnect and close. Send
the payload synchronously in the closure and keep both closures bounded.

Create one worker with `Session::room_playout` and keep it across route
replacements so it retains the playout replay floors. Start a device callback
with `Session::start_room_playback` using the original completed enter-view
stamp, authenticated local slot and a fresh increasing route ID. A display
roster without authenticated slot bindings cannot authorize this route.

Pass the original stamp, authenticated parent kind and bytes, exact
`PacketOrigin`, route ID and burst to `Session::receive_room_packet`. The
session copies the stable member from `Roster::resolve_slot` using the
packet's stamp and slot while holding the owner lock. `Room` and `Playout`
then check that mapping against the packet's original origin and the active
room and route before queueing. `Session::play_room_due` rechecks admission,
decodes the due mix and queues PCM to the bound device writer under that lock.
The native playback callback reads only its ring.

On the same worker, stop playback before publishing a roster observation
that replaces its authority. Run `Session::sync_room_playback` after Control
or roster changes before resuming packet or mix work. Sync, receive and mix
retire the worker and silence the device callback on loss of authority. Slot
conflict also retires the route. Control revokes the device ring immediately
when a move enters pending state, on deafen or interruption, and when placement
changes or the session disconnects. A denied move can admit a fresh route once
the original room is confirmed again.

Synthetic tests exercise the actual room admission and mixer, including
wrap, jitter, marker handling, revocation and slot reuse. The session tests
also exercise muted join, gated capture, stale packet origin and reconnect
with a synthetic peer, encoder and decoder. Opus interoperability, device
audio and live packet transport remain unverified.

## Encrypted room transport experiment

[Media](../experiments/connection/media.rs) owns the connection's
[VoiceFrames](../experiments/command-frames/voice.rs) for encrypted type 0
traffic. Construct it once on the serialized session owner with the verified
binding, matching local slot and independent starting positions. Keep it
through room moves. The media owner guards a capture ring from its
first admitted transmit operation. On withdrawal revoke capture through
Control and drop the media owner immediately, including between calls.
Before the first transmit, Control alone owns capture revocation.

Use one immediate write per sealed capture or end marker. Never reuse a
position after a failed write. A receiver needs independent evidence of
the original encrypted datagram, its position, speaker and burst. Recheck
both slots against the roster at the authenticated observation stamp. A current slot alone cannot establish
the origin of delayed speech. The experiment rejects plaintext, whisper
and unverified traffic. Synthetic vectors cover both directions. Stock
peer compatibility and device audio still require live validation.
