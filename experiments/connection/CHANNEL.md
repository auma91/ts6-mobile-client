# Established channel text experiment

Use [channel](channel.rs) on one serialized owner. Start [login](login.rs)
only after independent peer verification, key confirmation and identity
exchange on the approved connection. The opening by itself supplies none
of them. A separately approved disposable exchange can test possession
of the session key. It cannot authorize login.

## Carrying the original proof socket into login

Use [Pending::from_receipt](login/start.rs) for the direct path. Keep its
two outputs together on the same Driver connection. Obtain independent
peer evidence before reporting verification. Use the original
`UdpSetupClock` for both acquisition and the Driver, then call
`UdpProofHandoff::take_verified_peer` on that Driver. Its one-use setup
token binds to the held socket. A different clock origin, deadline,
context, endpoint, or token ends the transition. Only after authentication
may the backend consume that same handoff in `Pending::start`. This queues
clientinit on the verified transport. It cannot initiate another socket.

An authenticated initserver assigns the nonzero slot to future headers.
Previously sealed ACKs and pending retries keep their exact original bytes.
The TS6 self check follows the [public identity UID calculation](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/identity.ts)
using SHA-256 of the disposable public identity string. Check the
[display sample](login/progress.rs) before consuming the settled login.
It requires matching welcome provenance and a closed mic. Unavailable
observations are distinct from seeing no other regular occupants.
Neither case grants a complete roster or permission to send messages.

## Connected UDP lab for #10 and #12

[`login::udp::UdpPort::new`](login/udp.rs) takes exclusive ownership of the
already-connected UDP socket from that setup. Supply the original local
address, Driver-issued `SetupBinding` and `Authentication`, transport
`Binding`, absolute deadline and a live `Current` sampler. Both endpoints
must be loopback with nonzero ports. The adapter checks the socket against
the supplied endpoints and enables nonblocking mode. It never binds, dials,
redirects or derives trust from those addresses. The owner must ensure
socket provenance, no cloned handles, a clean receive path and fresh keys
and positions. The opening handoff stays sealed. Live traffic remains disabled.

Move the port into `Established::new` with the same binding and deadline.
Pass that owner and the original setup into `Login::start` through `Session`.
Keep the build, disclosure and admission checks in place. Both samplers must
read the same authorized connection and monotonic clock. Keep the original
candidate context in `Current` even after Control issues its separate context.
Return `None` immediately on cancellation, lost consent or uncertainty.
Keep callbacks bounded, synchronous and free of reentry. The adapter checks
authority around each socket operation. Scope changes, clock reversal and
expiry retire the port. A completed send cannot be recalled. A read checks
the actual source and rejects oversized or truncated input before exposing
any bytes. The 500-byte limit follows the [framing lab](../command-frames/README.md).

For Channel, install `with_channel` before moving the port. Publish each
route change in a `Cell<Option<Route>>` on the same serialized owner.
The lookup callback must consume original `Ingress` evidence for the exact received datagram on this
connection, including receipts and repeats. Registration's first route
check activates the lookup. UDP supplies no placement history. Never stamp
a delayed packet with the current route, infer its origin from queue order
or reuse evidence for identical bytes. Return `None` for missing or ambiguous
evidence, which ends the channel. Without an independent source, omit
`with_channel` and stop at login. The adapter retains at most one result,
consumed immediately by the channel before framing or a blocked ACK.

Registration installs a `ChannelGuard` on the original port. Forward
`install_guard` through any wrapper. Ports that run callbacks before writing
must check the guard after those callbacks, immediately before the write.
UDP reads the route cell directly after the last authority and time sample.
No callback runs between that sample and the write.
The guard checks placement, send permission and the weak request reference.
Losing send permission alone still permits reads, ACKs and disconnect.

Each read or write carries the earliest applicable absolute cutoff from
the framing layer. The socket checks it after the final authority sample.
This includes the last outstanding receipt window even when sending an
ACK for unrelated input. If that window closes first, retire the transport
without acknowledging input that the owner must discard.

During quit the closing deadline can shorten this window. After a receive
or ACK, a valid but expired clock
sample still reaches the terminal drain so it can retain an authenticated
denial. Expiry cannot authorize another write or confirm a late success.
Withdrawal, changed scope and clock reversal still invalidate the result.

Only the coordinator with explicit loopback consent should run the
[ignored UDP tests](login/tests/established_udp.rs) from this directory.
They use synthetic Driver evidence, encrypted login and receipt fixtures,
and an independent one-use ingress record. They also check withdrawal,
destination changes, clock limits and truncation. These tests cannot prove
live authentication, interoperability or server admission.

```powershell
cargo test --offline --locked -j2 --lib login::tests::established_udp:: -- --ignored
```

## Observe initial self mute

For a quiet authenticated test session, use the optional
[post-welcome update](login/mute.rs) before channel handoff.
Keep capture closed throughout. After Driver accepts the complete tree,
call [MuteBinding::prepare](../../crates/session/src/transport/welcome/mute.rs)
on that Driver before Control admission. This consumes the private own slot
from the accepted tree once. Call `bind` only after successful admission
with the new Control context. Discard the binding on interruption.

Pass the settled login continuation and the resulting `SelfMute` to
`mute::Pending::begin`. The completion sequence must still match.
Sample the current authorized Control snapshot on this serialized owner.
The existing port must also enforce live authorization and the deadline
at every I/O. Return no snapshot on withdrawal or loss. Keep stepping with
the next original command sequence. Only `Update` consumes a sequence.
An unrelated command, a gap or an early response ends this limited exchange.
Recheck visibility after any update.

Local capture closure, command queueing, packet receipt and the observed
input flag are distinct. Only the admitted slot's explicit input flag
changes the observation. Finish once the request drains and the most
recent own observation is muted. A premature finish consumes the owner.
Keep the returned continuation on its original connection and revalidate
placement before further use. Retire the observation on teardown or any
gap in the authenticated stream. Never infer mute from join, the cause
of a change or continuing mute from this post-welcome sample.

## From login to channel text

Drive `Login::step` in order. A true `settled()` confirms a complete tree,
the setup receipts and a framing boundary. It does not poll the port.
A departure or move can still be queued behind the final receipt. Process
queued input and apply the original frames in order before using the view.
Recheck settlement after each turn and retain the original deadline. If
the owner cannot establish current visibility, invalidate membership.
For display only, sample
`Login::observed_occupants` with the authenticated local member and a
server-scoped UID lookup. Present unavailable evidence as unknown. The sample
can be partial and expires on new input or setup loss. A command ID gap
revokes even a completed member view and suppresses further samples during
that login. A display sample cannot authorize
a roster, speaking, sending text or identifying a speaker.

Use `complete_member_view` only with independent evidence of completeness.
After the tree settles, call `finish()`. Complete independent admission before
passing the continuation to `Registration::continue_login`.
Keep the same encrypted port, sequencing, retransmission history and session
deadline. Never reopen the socket to simulate this handoff. Publish any
complete member evidence before pumping the channel.

Revoke the membership witness at the source on a gap, unsubscribe or loss
of visibility, including during `Backend::bind_context`. Before `finish()`,
call `Login::invalidate_member_view` with the original setup token. After
`finish()`, call `Continuation::invalidate_member_view` with that token.
If ownership has already transferred, drop the channel before publication
to retire the unpublished witness. Never reuse a revoked view.

Supply Chat's membership and permissions separately from the roster.
Even a receive-only member needs this feed. After enabling Chat, use the
current chat scope and next dense sequence with
`Session::replace_chat_membership` before routing text. For a Chat feed gap
alone, call `Session::invalidate_chat_membership`. If placement is still
confirmed, republish its current route with `can_send == false` so packet
ACKs can continue while Chat waits for fresh membership. Never retry a
pending write under lost authority. Publishing `None` retires the channel.
Use it when placement or connection authority is lost. An observed name or
roster stamp cannot grant permission.

For native callers, publish `Session::channel_text_route` through
`Route::from_projection` between session operations. Transport callbacks
read the published sample without reentering the lock. After releasing the
Driver borrow, pass `Notification::as_roster_channel_notification()` to
`Session::receive_roster_channel_text` with the original ingress evidence.

## Channel owner contract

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
3. For a separately established channel, consume the registration once
   with the issued context, last consumed wire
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
Roster with synthetic packets. The [login tests](login/tests.rs)
exercise transfer and invalidation on the original port. Live authentication,
server interoperability and remote slot release still require separate proof.
