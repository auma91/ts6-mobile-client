# Initial channel view

The [decoder](../crates/session/src/transport/welcome.rs) handles the interval between authenticated login and the first complete channel list. It does not open sockets, authenticate clients, interpret raw packets, subscribe to channels or transmit audio.

## Adapter handoff

1. Create a fresh `Welcome` for the connection with the `SetupToken` supplied by `Backend::authenticate`. Feed only authenticated, ordered, reassembled command payloads. The token distinguishes callbacks and does not prove authentication.
2. Pass `initserver`, `channellist`, client entry, move and leave events and `channellistfinished` to `receive` with the token captured at registration. Handle unrelated commands outside this decoder. A terminal event, kick, ban, timeout or transport error always takes priority. Never carry the pending list across reconnects.
3. Drop stale callbacks. On other decoding failures stop setup and dispose of the connection. A host-requested quit requires a best-effort disconnect before returning to the server picker. The adapter owns that action.
4. Move each event from `Step::incoming` through `Backend::poll_frame` with its original candidate context and increasing sequence. `Incoming::WelcomeAdmitted` carries the admission from `initserver`. `Incoming::Welcome` carries the complete tree and confirmed self-placement. Both retain the original setup token. During polling and queue inspection the driver checks that token and the candidate context before acting on either frame. A foreign or expired admission cannot advance the sequence or trigger a quit. Never relabel setup frames with the issued context after binding.
5. On `Event::Ready`, use `Driver::ready` or `Driver::reconnect`. Successful binding installs the tree and its names in the first snapshot of the issued context. The synchronization frame consumes the tree's sequence. For example, admission at 1 and completion at 2 leave 3 available for the first bound update, including one prefetched during binding. Never allocate another sequence or call `replace_tree` for the welcome. Failed binding drops the pending view.
6. Read `Control::tree(cursor)` and `Control::room_name(cursor, channel)` with the same current snapshot cursor. Refresh the cursor after a revision change. An accepted unnamed replacement clears the names even if the room IDs and structure match. An invalid replacement preserves the confirmed tree. Loss and close clear both rooms and names. Room visibility stays unknown until membership evidence arrives. Talk permission starts unknown and the microphone stays closed.

## Adapter compatibility

Legacy backends can still send `Incoming::Admitted` and `Incoming::Synchronized(channel)` and supply later trees through `Control::replace_tree`. These raw inputs carry no token or names. The driver cannot distinguish raw inputs from different connections with identical candidate IDs. The backend must isolate those queues and discard stale callbacks. Converting decoder output to raw inputs loses that protection.

Adapters matching variants must handle `Step::Admitted(_)`, `Incoming::WelcomeAdmitted(_)` and `Incoming::Welcome(_)`. Move frames through queues because `Frame` and `Incoming` do not implement `Copy` or `Clone`. `Step::incoming` consumes the step. The decoder's `welcome::Admission` travels with the frame. The separate one-use `Admission<'_>` for synchronous binding is borrowed and cannot be retained.

Names are unescaped once. The decoder rejects ambiguous sibling order, missing parents, cycles, ambiguous self-placement, invalid identifiers and control characters. Partial trees are never published. Bounds are 64 KiB per command, 8 MiB per welcome, 512 fields per row, 4,096 rooms and 256 UTF-8 bytes per name. These are local resource limits. Test larger deployments and unusual channel names before expanding support.

## Reference and evidence

The HoneyBBQ TypeScript library describes the [welcome boundary](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.ts#L1796-L1818) and [sibling order](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/channel-tree.ts#L28-L46). No upstream source, assets, credentials, signatures or example recordings are bundled.

Run `cargo test --locked --offline -p ts6-session --lib welcome` for original synthetic cases including an end-to-end driver simulation with a mock backend. A separate local comparison used only the first 11 command strings in each [public TS3 and TS6 welcome fixture](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/view-recordings.ts). Both produced seven rooms, the expected sibling order and parent grouping, one locked room and correct placement. This comparison did not execute upstream JavaScript. It demonstrates command compatibility with the examples only. No live endpoint or password was used.
