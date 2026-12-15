# Initial channel view

The [decoder](../crates/session/src/transport/welcome.rs) handles the interval between authenticated login and the first complete channel list. It does not open sockets, authenticate clients, interpret raw packets, subscribe to channels or transmit audio.

## Adapter handoff

1. Create a fresh `Welcome` for the connection with the `SetupToken` supplied by `Backend::authenticate`. Feed only authenticated, ordered, reassembled command payloads. The token distinguishes callbacks and does not prove authentication.
2. Pass `initserver`, `channellist`, client entry, move and leave events and `channellistfinished` to `receive` with the token captured at registration. Handle unrelated commands outside this decoder. A terminal event, kick, ban, timeout or transport error always takes priority. Never carry the pending list across reconnects.
3. Drop stale callbacks. On other decoding failures stop setup and dispose of the connection. A host-requested quit requires a best-effort disconnect before returning to the server picker. The adapter owns that action.
4. Pass the output of `Step::incoming` through the existing `Backend::poll_frame` path using the original context and monotonically increasing sequence. Wait for confirmed self-placement and a complete tree. Use `Driver::ready` or `Driver::reconnect` before publishing the snapshot through `Control::replace_tree` under the issued context. Discard it if admission fails. Keep room visibility unknown until membership evidence arrives. Talk permission remains unavailable and the microphone stays closed.

Names are unescaped once. The decoder rejects ambiguous sibling order, missing parents, cycles, ambiguous self-placement, invalid identifiers and control characters. Partial trees are never published. Bounds are 64 KiB per command, 8 MiB per welcome, 512 fields per row, 4,096 rooms and 256 UTF-8 bytes per name. These are local resource limits. Test larger deployments and unusual channel names before expanding support.

## Reference and evidence

[Soundstage's session](https://github.com/bderkhan/soundstage-ts6/blob/c9216c6a15267878515ff2d41d02222500177930/session.mjs#L125-L159) waits for the server view and handles a forced exit before enabling voice. Its [locked TypeScript dependency](https://github.com/bderkhan/soundstage-ts6/blob/c9216c6a15267878515ff2d41d02222500177930/package-lock.json#L328-L331) describes the [welcome boundary](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.ts#L1796-L1818) and [sibling order](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/channel-tree.ts#L28-L46). No upstream source, assets, credentials, signatures or example recordings are bundled.

Run `cargo test --locked --offline -p ts6-session --lib welcome` for original synthetic cases including an end-to-end driver simulation with a mock backend. A separate local comparison used only the first 11 command strings in each [public TS3 and TS6 welcome fixture](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/view-recordings.ts). Both produced seven rooms, the expected sibling order and parent grouping, one locked room and correct placement. This comparison did not execute upstream JavaScript. It demonstrates command compatibility with the examples only. No live endpoint or password was used.
