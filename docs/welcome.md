# Initial channel view

The [decoder](../crates/session/src/transport/welcome.rs) handles the interval between authenticated login and the first complete channel list. It does not open sockets, authenticate clients, interpret raw packets, subscribe to channels or transmit audio.

## Adapter handoff

1. Create a fresh `Welcome` for the connection with the `SetupToken` supplied by `Backend::authenticate`. Feed only authenticated, ordered, reassembled command payloads. The token distinguishes callbacks and does not prove authentication.
2. Pass `initserver`, `channellist`, client entry, move and leave events and `channellistfinished` to `receive` with the token captured at registration. Handle unrelated commands outside this decoder. A terminal event, kick, ban, timeout or transport error always takes priority. Never carry the pending list across reconnects.
3. Drop stale callbacks. On other decoding failures stop setup and dispose of the connection. A host-requested quit requires a best-effort disconnect before returning to the server picker. The adapter owns that action.
4. Move each event from `Step::incoming` through `Backend::poll_frame` with its original candidate context and increasing sequence. The complete view travels in one `Incoming::Welcome` frame with its setup token and confirmed self-placement. The driver ignores foreign tokens before advancing the sequence, even when two drivers share the same candidate and room IDs.
5. On `Event::Ready`, use `Driver::ready` or `Driver::reconnect`. Successful binding installs the tree and its names in the first snapshot of the issued context. The synchronization frame consumes the tree's sequence. For example, admission at 1 and completion at 2 leave 3 available for the first bound update, including one prefetched during binding. Never allocate another sequence or call `replace_tree` for the welcome. Failed binding drops the pending view.
6. Read `Control::tree(cursor)` and `Control::room_name(cursor, channel)` with the same current snapshot cursor. Refresh the cursor after a revision change. An accepted unnamed replacement clears the names even if the room IDs and structure match. An invalid replacement preserves the confirmed tree. Loss and close clear both rooms and names. Room visibility stays unknown until membership evidence arrives. Talk permission starts unknown and the microphone stays closed.

## Adapter compatibility

Placement-only adapters can continue to send `Incoming::Synchronized(channel)` and supply later trees through `Control::replace_tree`. That path supplies no names. Adapters matching every `Incoming` variant must handle `Welcome`. Move frames through queues because `Frame` and `Incoming` no longer implement `Copy` or `Clone`. `Step::incoming` consumes the step, and `InitialView` no longer exposes detached rooms or names. The one-use `Admission<'_>` is borrowed for synchronous binding and cannot be retained. The backend remains responsible for tagging authenticated inputs at registration.

Names are unescaped once. The decoder rejects ambiguous sibling order, missing parents, cycles, ambiguous self-placement, invalid identifiers and control characters. Partial trees are never published. Bounds are 64 KiB per command, 8 MiB per welcome, 512 fields per row, 4,096 rooms and 256 UTF-8 bytes per name. These are local resource limits. Test larger deployments and unusual channel names before expanding support.

## Reference and evidence

Desktop reference's session waits for the server view and handles a forced exit before enabling voice. Its locked TypeScript dependency describes the [welcome boundary](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.ts#L1796-L1818) and [sibling order](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/channel-tree.ts#L28-L46). No upstream source, assets, credentials, signatures or example recordings are bundled.

Run `cargo test --locked --offline -p ts6-session --lib welcome` for original synthetic cases including an end-to-end driver simulation with a mock backend. A separate local comparison used only the first 11 command strings in each [public TS3 and TS6 welcome fixture](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/view-recordings.ts). Both produced seven rooms, the expected sibling order and parent grouping, one locked room and correct placement. This comparison did not execute upstream JavaScript. It demonstrates command compatibility with the examples only. No live endpoint or password was used.
