# Classic channel text wire codec

The codec lives in `ts6_session::chat::wire`. Its inputs are an admitted Control command for sending and a complete authenticated command payload for receiving. The transport still owns packet authentication, reassembly, ordering and connection lifetime.

## Native Rust Session

Give the backend a clone of `Payloads` and pass the same handoff to `Session::enable_chat`. Use `Session::draft_chat` and `Session::send_chat` for outgoing text. After polling a correlated `Event::Update` from the Driver, release the Driver borrow and pass its original context, sequence and update to `Session::update`. Read the resulting receipt and chat projection through `Session::recover` and `Session::chat_view`.

Publish a completed enter view with `Session::replace_roster_from_enter_view`. Pass the original `EnterViewBatch`, the originally stamped commands and the adapter's trusted UID lookup. The iterator and lookup run under the Session lock. Deliver the unchanged `RosterChannelNotification` through `Session::receive_roster_channel_text`, which reads Control and applies the roster and Chat checks under the same lock. Supply Chat membership and send permissions separately through `Session::replace_chat_membership`. Displayed roster rows provide scoped sender identity evidence. Effective talk capability comes from Control permissions.

## Send

Use `outcome::CommandOutcomes::write_channel_text` in `Backend::send` or `Transport::enqueue` after reserving write capacity. Pass the original `Command`, the `Payloads` shared with `Chat` and the settled room. Pass `None` for an unsettled or unknown room. The codec checks schema, the full admitted context and the channel target, then encodes the exact staged payload before taking it once. Validation, tracking capacity and code exhaustion can reject before handoff, preserving the draft. A write error after handoff retires correlation and leaves Chat uncertain. Discard queued transport output when its route becomes stale and never retry a taken payload.

The tracked command is `sendtextmessage targetmode=2 msg=<escaped UTF-8> return_code=M`. The codec appends the generated code as a separate field after escaping the message. The standalone `write_channel_text` API still emits the uncorrelated form for adapters that handle completion independently. Mode 2 uses the server's current channel, so the command carries no client-selected destination field. A concurrent server-side move can change the placement the server uses to evaluate the command. The outgoing form and server behavior during a forced move are pending stock-client verification.

## Command outcomes

Create one `CommandOutcomes` per authenticated setup using its `SetupToken`. Keep it on the connection and bind it once to the context issued by Control. Every command on that connection that uses a return code must draw from this same allocator. Other command handlers use `reserve_code` and keep their own request records. Codes are positive 32-bit decimals and increase even when a write fails or a reservation is abandoned. After exhaustion, further reservations fail before handoff. A fresh setup has a fresh allocator. Room changes and callback registration do not reset it.

The tracker binds the complete Control command to its code before invoking the writer. It keeps at most `RECEIPT_CAPACITY` channel-text entries. Retain the returned `ChannelTextRequest` in the backend's request handle or the transport's matching request slot. Drop it on completion, cancellation or teardown to invalidate correlation. An unanswered write follows Control's existing timeout and uncertainty path.

Pass one complete ordered authenticated command to `CommandOutcomes::receive` as an `AuthenticatedOutcome`, preserving the original setup, bound context and transport sequence. Correlate at ingress in wire order before dispatching newer commands. Queue the resulting `Frame` with its original metadata if needed. The decoder accepts a single `error` with exactly one each of `id=N`, `msg=...` and `return_code=M` in any order. It validates the escaped message within the chat text limit and discards it. Missing or duplicate fields, unknown fields, multiple rows, malformed values, retired codes and mismatched setup or context produce no update. A valid matching outcome consumes the code once. A zero ID maps to `Update::Ack(request, true)` and any valid nonzero ID maps to `Update::Ack(request, false)`. Feed the frame through the normal Driver and Control update path so receipt projection and the existing sequence and pending-request checks still apply.

Acceptance reports the server's command result. Acknowledgements leave chat history and echo state unchanged. Recipient delivery remains unverified.

## Receive

At authenticated ingress, build an `AuthenticatedNotification` from one complete `notifytextmessage` payload, its original admitted `Context`, Chat `Scope` and sequence on the dense chat feed. Pair it with the original `Stamp` of the completed roster view covering the event using `RosterChannelNotification::at_ingress`. Queue that value as a unit and deliver it to `receive_roster_channel_text`. Preserve both sequences and the full Control cursor through delayed work. Use `None` when the event has no authoritative slot evidence. Keep pending data on its original connection, and process placement, membership and notifications in wire order. Never use a newer scope or view stamp to replay an older event.

Install the authoritative visible roster through `Roster::replace_from_enter_view` after the adapter has identified a completed view boundary and reconciled moves and departures. Use a fresh roster for a new admitted Control context. `Roster::resolve_slot` requires the original view stamp and rejects stale slot bindings after view replacement or invalidation. Its stable `MemberId` supplies the Chat UID. Its decoded server UID must match any decoded `invokeruid` exactly, including case. The display name plays no part in routing. See [roster slot evidence](roster-slots.md).

Maintain Chat membership separately on the same dense chat feed as notifications. Supply the roster's stable IDs and confirmed channels with independently verified server, channel and private send permissions. The receive path checks that the roster and Chat agree on the local member and that the resolved sender belongs to the live channel in both projections. Receiving text confers no membership or send authority. `receive_channel_text` remains available for adapters with their own trusted slot resolver. Both entry points use the same decoder and claimed UID check.

The supported notification has exactly one each of `targetmode=2`, `msg`, `invokerid` and `invokername` in any order. It may also carry one `invokeruid` and one `timestamp`. The UID is an opaque value of 1 to 256 decoded UTF-8 bytes with no whitespace or control characters. The timestamp must be an unsigned 64-bit decimal integer and is discarded after validation. The decoder rejects duplicate fields, destination overrides, unknown fields, multiple rows, malformed UTF-8, raw control characters and unknown escapes. It checks the display name's syntax and size and discards it. Chat checks current placement and membership before accepting the mapped sender into the live conversation.

Chat checks the original scope and consumes the sequence before decoding an in-scope authenticated notification. Malformed text, unavailable or stale slot evidence from the same connection, and rejected senders consume that sequence without adding a message. Stale scopes and foreign connection tags leave the sequence untouched. Replays fail before slot lookup. A chat feed gap clears Chat membership and requires a new complete Chat membership snapshot. A roster observation gap invalidates slot evidence until a new completed enter view is installed.

The shared escape rules preserve spaces, pipes, slashes, backslashes and the standard escaped control characters. Decoded message length is bounded by the chat limit of 4,096 UTF-8 bytes. An outgoing control character without a supported escape fails before invoking the writer. A live notification carries no trusted send correlation, so it uses `echo: None` even for the local sender. Text notifications carry no command result, history or delivery evidence.

## Disconnect

The same setup owns the last command. In `Backend::quit` retire pending
requests and unsent output, then consume the tracker with `begin_quit`.
Use the original setup token and registered context. If admission occurred
before Control registration, bind the setup context for this last write.
Use the driver's clock and absolute quit deadline for writing and polling.

The [pinned disconnect procedure](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.ts)
uses reason 8 and a shutdown message. The Rust adapter emits one fixed
`clientdisconnect` with a new return code. A write error ends the attempt.
Keep the resulting `QuitDrain` until the backend closes. Poll in authenticated
order with the original sequence numbers. Keep transport loss, kicks and
bans on the existing failure path. Only a matching successful command result
confirms acceptance within the deadline. A matching rejection observed on
the final poll still stops automatic reconnect if time runs out. A timeout or
silent close leaves the remote outcome unknown. Check remote slot removal
separately with a consenting observer on each supported server build.

## Evidence

The pinned HoneyBBQ library shows channel target mode `2` and the four-field `notifytextmessage` form. The repository retains its MIT notice. [Target mode enum](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/enums.ts), [client test](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.test.ts), [MIT notice](../third-party/HoneyBBQ/LICENSE)

The pinned HoneyBBQ command tracker supplies a numeric `return_code` and matches the terminal `error` by the same field. The connection scope and resource limits here are local adapter rules. [Pinned command tracker](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/commands.ts)

ReSpeak's `Messages.toml` at `83cb8a94b65021bb8ec4beb339e5bfbdd93df60f` is a static reference for the optional escaped invoker UID and timestamp. The Rust tests use original synthetic strings and identities. [Pinned ReSpeak declarations](https://github.com/ReSpeak/tsdeclarations/tree/83cb8a94b65021bb8ec4beb339e5bfbdd93df60f)

Run `cargo test --locked --offline -j2 -p ts6-session --lib chat::wire` for synthetic codec and session cases. Stock peer interoperability remains unverified.

Run `cargo test --locked --offline -j2 -p ts6-bindings --all-features --lib chat::wire_tests` for the native Rust Session with a mock backend. The tests exercise staged command encoding, authenticated success and denial correlation through Driver, same-room sender mapping, and rejection of delayed events after reconnect and slot reuse.
