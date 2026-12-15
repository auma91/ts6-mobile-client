# Classic channel text wire codec

The codec lives in `ts6_session::chat::wire`. Its inputs are an admitted Control command for sending and a complete authenticated command payload for receiving. The transport still owns packet authentication, reassembly, ordering and connection lifetime.

## Send

Use `write_channel_text` during `Transport::enqueue` after reserving write capacity. Pass the original `Command`, the `Payloads` shared with `Chat`, and the authenticated connection's live `Context` and settled room. Pass `None` for an unsettled or unknown room. The codec checks schema, connection and channel target and encodes the exact staged payload before taking it once. Unsupported text returns a definite error before the writer is called, preserves the draft and creates no attempt. After the writer is called, a write error follows the existing uncertain handoff path. Discard pending transport output when its route becomes stale and never retry a taken payload. The adapter reports command completion independently through the existing Control acknowledgement path.

The outgoing shape is `sendtextmessage targetmode=2 msg=<escaped UTF-8>`. Mode 2 uses the server's current channel, so the command carries no client-selected destination field. Local placement checks cover the route known when the adapter writes. A concurrent server-side move can change the placement the server uses to evaluate the command. The exact outgoing form and server behavior during a forced move are pending stock-client verification.

## Receive

At authenticated ingress, build an `AuthenticatedNotification` from one complete `notifytextmessage` payload, its original admitted `Context`, Chat `Scope` and sequence on the dense chat feed. Pair it with the original `Stamp` of the completed roster view covering the event using `RosterChannelNotification::at_ingress`. Queue that value as a unit and deliver it to `receive_roster_channel_text`. Preserve both sequences and the full Control cursor through delayed work. Use `None` when the event has no authoritative slot evidence. Keep pending data on its original connection, and process placement, membership and notifications in wire order. Never use a newer scope or view stamp to replay an older event.

Install the authoritative visible roster through `Roster::replace_from_enter_view` after the adapter has identified a completed view boundary and reconciled moves and departures. Use a fresh roster for a new admitted Control context. `Roster::resolve_slot` requires the original view stamp and rejects stale slot bindings after view replacement or invalidation. Its stable `MemberId` supplies the Chat UID. Its decoded server UID must match any decoded `invokeruid` exactly, including case. The display name plays no part in routing. See [roster slot evidence](roster-slots.md).

Maintain Chat membership separately on the same dense chat feed as notifications. Supply the roster's stable IDs and confirmed channels with independently verified server, channel and private send permissions. The receive path checks that the roster and Chat agree on the local member and that the resolved sender belongs to the live channel in both projections. Receiving text confers no membership or send authority. `receive_channel_text` remains available for adapters with their own trusted slot resolver. Both entry points use the same decoder and claimed UID check.

The supported notification has exactly one each of `targetmode=2`, `msg`, `invokerid` and `invokername` in any order. It may also carry one `invokeruid` and one `timestamp`. The UID is an opaque value of 1 to 256 decoded UTF-8 bytes with no whitespace or control characters. The timestamp must be an unsigned 64-bit decimal integer and is discarded after validation. The decoder rejects duplicate fields, destination overrides, unknown fields, multiple rows, malformed UTF-8, raw control characters and unknown escapes. It checks the display name's syntax and size and discards it. Chat checks current placement and membership before accepting the mapped sender into the live conversation.

Chat checks the original scope and consumes the sequence before decoding an in-scope authenticated notification. Malformed text, unavailable or stale slot evidence from the same connection, and rejected senders consume that sequence without adding a message. Stale scopes and foreign connection tags leave the sequence untouched. Replays fail before slot lookup. A chat feed gap clears Chat membership and requires a new complete Chat membership snapshot. A roster observation gap invalidates slot evidence until a new completed enter view is installed.

The shared escape rules preserve spaces, pipes, slashes, backslashes and the standard escaped control characters. Decoded message length is bounded by the chat limit of 4,096 UTF-8 bytes. An outgoing control character without a supported escape fails before invoking the writer. A live notification carries no trusted send correlation, so it uses `echo: None` even for the local sender. Codec activity supplies neither server history nor receipt or delivery confirmation.

## Evidence

The pinned HoneyBBQ library shows channel target mode `2` and the four-field `notifytextmessage` form. The repository retains its MIT notice. [Target mode enum](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/enums.ts), [client test](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.test.ts), [MIT notice](../third-party/HoneyBBQ/LICENSE)

ReSpeak's `Messages.toml` at `83cb8a94b65021bb8ec4beb339e5bfbdd93df60f` is a static reference for the optional escaped invoker UID and timestamp. The Rust tests use original synthetic strings and identities. [Pinned ReSpeak declarations](https://github.com/ReSpeak/tsdeclarations/tree/83cb8a94b65021bb8ec4beb339e5bfbdd93df60f)

Run `cargo test --locked --offline -j2 -p ts6-session --lib chat::wire` for synthetic codec and session cases. Stock peer interoperability remains unverified.
