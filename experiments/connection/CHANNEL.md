# Established channel text experiment

Use [channel](channel.rs) on one serialized owner. Peer verification, login,
key confirmation, synchronized admission and the approved endpoint must
come from outside this experiment. The opening probe supplies none of them.

1. Keep one `Registration` on the original Backend connection from
   `authenticate`. Supply its exact session, epoch and peer in `Binding`.
   Reserve earlier return codes through this registration. Keep the issued
   `bind_context` value unchanged. Finish admission before opening the channel.
2. Share `Payloads` with Chat. Publish `Route::capture` from the admitted
   Control and Chat with the original setup token. Refresh after every placement
   or membership change, including permission changes in the same room.
   Receive-only members can still receive text and acknowledge packets.
   Withdraw immediately on unsettled placement, cancellation or uncertainty.
   Never reenter Control from the port. Supply live binding and monotonic time
   via `Port::sample` and the published placement via `ChannelPort::route`.
3. Consume the registration once with the issued context, last consumed wire
   sequence, fresh established framing owner at known boundaries, absolute
   deadline and exclusive nonblocking port. In `Backend::send`, pass the exact
   command and live route to `Channel::send`. Retain `Request` until retirement.
   Tick Control for application deadlines. Never replay a taken draft.
   After request retirement, a late packet ACK can drain the batch. A first
   write or retry without a live request and current send permission closes
   the transport because sealed packet positions cannot be skipped.
   While an inbound command is incomplete, only its transport ACKs may be
   sent. A prefix could announce a forced move. Classify the full command
   and refresh the route before allowing a first write or retry.
4. For each received datagram retain its route, positive wire sequence, next
   dense Chat sequence and original completed roster stamp (or `None`).
   The completing datagram supplies the metadata. Preserve it across queues.
   Drive one `step` per turn under the [established scheduling rules](../command-frames/README.md).
   Only `Outcome` yields a Driver frame. Apply its normalized event to Control.
   Packet ACKs only drain transport work. Neither result proves delivery.
5. Release the Driver borrow before consuming `Notification::receive` with
   the original projections. Advance the chat feed for in-scope notifications
   even on decode or sender rejection. Process membership in the same order.
   Keep teardown polls passive. Discard queues and drop the owner on loss,
   cancellation, scope change or error. Unknown commands end this channel-only
   experiment because they could invalidate placement. Reconnect requires
   independent admission, a new epoch, fresh framing and fresh roster evidence.

## Graceful close after channel admission

In `Backend::quit`, retire requests, take the channel from the connection and
call [`channel.begin_quit(clock, deadline_ms)`](channel/closing.rs) once. Store
the returned `Closing` on that connection. The call consumes the channel even
on failure. It keeps the same port, binding, framing positions, setup, issued
context, room, placement scope and return-code allocator. The Driver clock and
`Port::sample` must share a monotonic origin. Pass the unchanged absolute Driver
deadline. The original session deadline and the one-second quit limit still
apply. Keep sampling the live placement and cancellation authority through
close. Receive-only placement permits disconnect. Never republish a retired
route to enable it.

The [existing quit codec](../../docs/channel-text-wire.md#disconnect) reserves
the next code and supplies the complete command. One nonblocking turn must
find an empty receive path and write the whole datagram. Any queued input,
live request, sealed chat batch, blocked reply or unfinished inbound prefix
prevents quit. The transport reports held replies and command fragments
directly. Close never waits for them or retries chat.
A short, blocked, interrupted or otherwise uncertain quit write ends the attempt.

Forward only `Closing::poll_quit()` from `Backend::poll_quit`, one turn per
poll. Continue polling under the Driver deadline, including on quiet reads.
The drain can ACK ingress but cannot retransmit quit. It discards text,
rejects unknown commands and feeds only ordered authenticated results to
`QuitDrain`. A packet ACK alone leaves the drain pending. Only a fresh matching
success whose ACK completes before the deadline confirms command acceptance.
A matching rejection seen on the final poll stops reconnect even if its ACK
blocks or uses the last millisecond. Cancellation, a changed binding or a
withdrawn placement invalidates either result.
Dropping the drain cancels it. Timeout, cancellation and loss leave the remote
outcome unknown. Verify slot removal separately with an authorized observer.

The [in-memory tests](channel/tests.rs) exercise Driver, Control, Chat and
Roster with synthetic packets. Opening, login integration, pre-channel quit
and live interoperability remain outside this path.
