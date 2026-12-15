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

## Optional initial visible members

1. A backend that can independently identify an authoritative completed visibility view creates `Welcome::with_members` during authentication. Use `receive_ordered` with the original setup token and positive connection sequence for each relevant authenticated command. Queue any resulting `Step::incoming` with the same sequence and candidate context. The decoder uses `initserver.aclid` as the local slot. It retains only the slot, channel, nickname, client type and user UID fields needed by the roster. Collection has the same command, field and byte limits as the welcome, plus the roster's 4,096-row limit including query rows.
2. Call `complete_member_view` at the backend's independent completion boundary with its original sequence. It can precede or follow `channellistfinished`. The channel marker, observed counts and timing can only describe the evidence already received. A backend without a membership completion signal leaves membership unknown. If the stream has a gap, a visibility change, an interruption, or a move or departure outside the decoder's inputs, call `invalidate_member_view` on the original token before queueing any associated work. Continue this check through `bind_context` and until publication. Moves, departures, duplicate slots and ambiguous ordering observed by the collector revoke membership evidence. Keep the decoder alive until publication and discard it when the connection ends.
3. At `Event::Ready`, release the driver poll borrow. For the native Rust bindings, pass `ts6_bindings::roster::WelcomeMembers { completed, local, lookup }` to `Session::open_driver_with_members` or `Session::reconnect_driver_with_members`. Supply the one-use completion as `Some(completed)` when available, the trusted local member ID and the connection's UID lookup. The lookup runs synchronously with the driver borrowed and must never reenter Session. Keep UIDs out of diagnostics.
4. Open returns the Session and a `WelcomeOutcome`. Reconnect returns the outcome after binding the original driver and replacing the roster under the session lock. An outer `Err` means channel admission failed. On success, read `named_tree` and `roster_snapshot` with the same current snapshot cursor.

| WelcomeOutcome | What the adapter can use |
| --- | --- |
| `Published(stamp)` | The visible members and slot assignments at the issued cursor. Preserve the stamp's independent completion sequence when tagging channel text at ingress. |
| `ChannelOnly` | The tree and confirmed placement. Evidence was absent or ineligible, for example after a prefetched bound frame. |
| `Rejected(error)` | The tree and confirmed placement. Publication failed during validation or the evidence lost authority. No partial rows or slots survive. |

For both outcomes without a stamp, membership is unknown. Wait for a newer authoritative baseline. Keep subsequent observations ordered beyond the completion boundary. Loss retires slot assignments. After reconnect discard the old stamp even if slot numbers repeat. Chat retains its history and requires fresh membership and permissions in its new scope. Member talk power starts unknown.

Session calls `Driver::ready_with_members` or `Driver::reconnect_with_members` and consumes `Admitted::publish` on a fresh roster before exposing the new context. Owners using Control directly must perform these steps themselves. The driver matches the decoder and tree sequence, binds callbacks through `Backend::bind_context` and captures the issued cursor. A Control revision, driver frame or backend invalidation can prevent publication. The roster checks the whole batch and rechecks the welcome witness after UID lookup, immediately before committing rows and slot bindings.

If an optional entry after `channellistfinished` invalidates membership, subsequent entries before the independent boundary are discarded and the completed channel view remains usable.

## Reference and evidence

The HoneyBBQ TypeScript library describes the [welcome boundary](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/client.ts#L1796-L1818) and [sibling order](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/core/channel-tree.ts#L28-L46). No upstream source, assets, credentials, signatures or example recordings are bundled.

Run `cargo test --locked --offline -p ts6-session --lib welcome` for original synthetic cases including an end-to-end driver simulation with a mock backend. A separate local comparison used only the first 11 command strings in each [public TS3 and TS6 welcome fixture](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/testing/view-recordings.ts). Both produced seven rooms, the expected sibling order and parent grouping, one locked room and correct placement. This comparison did not execute upstream JavaScript. It demonstrates command compatibility with the examples only. No live endpoint or password was used.

Run `cargo test --locked --offline -j 2 -p ts6-bindings --test facade welcome_members` for synthetic public Session tests covering independent completion, rejected or missing evidence, driver binding, loss and reuse of a slot after chat reconnect. A live backend still needs its own evidence for an authoritative completed visibility boundary.
