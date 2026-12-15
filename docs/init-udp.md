# Loopback UDP opening

The UDP driver runs the hello and cookie echo on one nonblocking loopback socket. It transfers that socket and the accepted public challenge into a puzzle handoff. The socket stays private and open until the handoff is dropped. [Driver source](../crates/session/src/transport/init1/udp.rs), [full connection issue](https://github.com/auma91/ts6-mobile-client/issues/10), [Init1 codec and outstanding live gates](init1.md).

## Owner loop

1. Resolve the route on the session's monotonic clock and approve the exact address and port. In the approved acquisition path, explicitly authorize the `ClientBuild` with `LoopbackAuthorization::for_build(&build)`. The library relies on the owner to authorize that descriptor and the route.
2. Call `authorization.begin(&mut resolver, attempt, approved_endpoint, unix_seconds, nonce)`. The resolver checks both the server and epoch, then validates the exact address and port before consuming its one-use preview. A wrong server or epoch leaves the preview available for the approved attempt. The `Opening` uses the descriptor supplied to the authorization call. Supply a fresh nonce and the current Unix time for each attempt. The loopback example supplies deterministic fixture values. Both IPv4 and IPv6 loopback literals are supported. All other destinations and port zero are rejected before socket creation.
3. Pass the resulting `AuthorizedOpening` to `UdpOpening::bind`. The driver binds an ephemeral local port of the corresponding loopback family. Call `opening.poll(attempt, approved_endpoint)` on the serialized owner loop. Each call attempts at most one send and eight receives. There is no background thread or waker. Schedule another turn after `Pending`, including when no packets arrive. The clock must remain monotonic across the resolver, opening and puzzle.
4. On `Ready(Ok(handoff))`, continue with `handoff.poll_puzzle(round_budget)` on the same owner loop. The puzzle uses the original setup deadline. The handoff exposes the local address for verification and keeps the socket private. Treat both opening and puzzle `Ready` results as terminal for their respective operations. Drop the current owner to cancel or release the socket.

Before sending the first hello or echo, the driver discards queued datagrams until a nonblocking receive reports an empty queue. It defers the send if it uses the turn's receive budget first. A first send that hits backpressure or is interrupted requires a fresh drain on the next turn. After a completed send, the driver checks queued replies before retrying the current step. Retries use the codec's one-second interval. If an accepted reply advances the exchange, any pending retry for that step becomes obsolete. The original absolute deadline applies throughout, including while draining the queue or waiting for a reply.

The empty-queue observation and the send are separate OS calls. A datagram can arrive between them, and an earlier datagram can reach the queue after the send. Queue ordering cannot establish when the peer produced a packet or authenticate the peer. The socket remains restricted to loopback.

The owner supplies the active attempt and exact approved endpoint on each opening poll. A wrong server or epoch returns `Stale`, and a changed address or port returns `Endpoint`. The codec receives the actual source with the attempt belonging to that socket. The driver receives ordinary UDP datagrams into a full-size buffer and discards oversized packets before parsing. The codec ignores packets from unexpected sources, packets with invalid framing and out-of-order replies. A correctly framed challenge with invalid puzzle parameters returns `Protocol`. Terminal errors release the opening's socket.

## Verification

```powershell
cargo test --locked --offline -p ts6-session --lib transport::init1 -j 2
cargo check --locked --offline -p ts6-session --example init1_loopback -j 2
cargo clippy --locked --offline -p ts6-session --all-targets -j 2 -- -D warnings
```

The unit tests use an in-memory datagram port and a manual clock. For a separate socket check, run `cargo run --locked --offline -p ts6-session --example init1_loopback -j 2`. The example checks 30 IPv4 loopback exchanges against a synthetic peer, verifies both sends came from the handed-off socket, finishes each puzzle and checks that no further datagram was sent. Socket evidence covers only loopback behavior with the synthetic peer.
