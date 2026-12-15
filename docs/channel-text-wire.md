# Classic channel text wire codec

The codec lives in `ts6_session::chat::wire`. Its inputs are an admitted Control command for sending and a complete authenticated command payload for receiving. The transport still owns packet authentication, reassembly, ordering and connection lifetime.

## Send

Use `write_channel_text` during `Transport::enqueue` after reserving write capacity. Pass the original `Command`, the `Payloads` shared with `Chat`, and the authenticated connection's live `Context` and settled room. Pass `None` for an unsettled or unknown room. The codec checks schema, connection and channel target and encodes the exact staged payload before taking it once. Unsupported text returns a definite error before the writer is called, preserves the draft and creates no attempt. After the writer is called, a write error follows the existing uncertain handoff path. Discard pending transport output when its route becomes stale and never retry a taken payload. The adapter reports command completion independently through the existing Control acknowledgement path.

The outgoing shape is `sendtextmessage targetmode=2 msg=<escaped UTF-8>`. Mode 2 uses the server's current channel, so the command carries no client-selected destination field. Local placement checks cover the route known when the adapter writes. A concurrent server-side move can change the placement the server uses to evaluate the command. The exact outgoing form and server behavior during a forced move are pending stock-client verification.

## Receive

Pass one complete `notifytextmessage` payload with its original authenticated `Context`, `Scope` and dense chat sequence to `receive_channel_text`. Preserve those values across delayed work. Update placement and membership in wire order. The lookup must resolve a connection-local `invokerid` slot using the authoritative assignment for the original scope and event sequence. Return `None` when that assignment is unavailable or ambiguous. Return the stable chat identity and, when known, the exact server UID from that same assignment. If the notification includes `invokeruid`, the codec decodes it and requires an exact match to the authoritative server UID before projecting the message. A nickname, a claimed UID, or a later occupant of a reused slot cannot establish the sender's stable chat identity.

The supported notification has exactly one each of `targetmode=2`, `msg`, `invokerid` and `invokername` in any order. It may also carry one `invokeruid` and one `timestamp`. The UID is an opaque value of 1 to 256 decoded UTF-8 bytes with no whitespace or control characters. The timestamp must be an unsigned 64-bit decimal integer and is discarded after validation. The decoder rejects duplicate fields, destination overrides, unknown fields, multiple rows, malformed UTF-8, raw control characters and unknown escapes. It checks the display name's syntax and size and discards it. Chat checks current placement and membership before accepting the mapped sender into the live conversation.

Chat checks the original scope and consumes the sequence before decoding an in-scope authenticated notification. Malformed text and unresolved senders consume that sequence without adding a message. Stale and foreign scopes leave the sequence untouched. Replays fail before slot lookup. A real gap clears membership and requires a new complete membership snapshot.

The shared escape rules preserve spaces, pipes, slashes, backslashes and the standard escaped control characters. Decoded message length is bounded by the chat limit of 4,096 UTF-8 bytes. An outgoing control character without a supported escape fails before invoking the writer. A live notification carries no trusted send correlation, so it uses `echo: None` even for the local sender. Codec activity supplies neither server history nor receipt or delivery confirmation.

## Evidence

The pinned HoneyBBQ library shows channel target mode `2` and the four-field `notifytextmessage` form. The repository retains its MIT notice. [Target mode enum](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/enums.ts), [client test](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.test.ts), [MIT notice](../third-party/HoneyBBQ/LICENSE)

ReSpeak's `Messages.toml` at `83cb8a94b65021bb8ec4beb339e5bfbdd93df60f` is a static reference for the optional escaped invoker UID and timestamp. The Rust tests use original synthetic strings and identities. [Pinned ReSpeak declarations](https://github.com/ReSpeak/tsdeclarations/tree/83cb8a94b65021bb8ec4beb339e5bfbdd93df60f)

Run `cargo test --locked --offline -j2 -p ts6-session --lib chat::wire` for synthetic codec and session cases. Stock peer interoperability remains unverified.
