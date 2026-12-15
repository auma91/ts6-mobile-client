# UDP opening, response and command receive

The UDP driver runs the hello, cookie echo, opt-in step 4 and opt-in initial command receive on one nonblocking loopback socket. The socket stays private throughout the exchange. [Driver source](../crates/session/src/transport/init1/udp.rs), [full connection issue](https://github.com/auma91/ts6-mobile-client/issues/10), [Init1 codec and outstanding live gates](init1.md).

## Foreground connected socket

The separate [Windows foreground probe](../experiments/connection/README.md#foreground-windows-opening)
uses `UdpOpening::adopt_connected`. After independent approval the owner
provides an untouched opening and transfers exclusive ownership of a fresh
socket connected to the exact preview. Never retain a clone. The driver
can check the peer and deadline but cannot establish socket history.
Connected writes use the socket's peer throughout, including step 4, replay
and ACKs. An unexpected or lost peer terminates setup. No fallback to
unconnected sends, trust grant or login is available.

## Loopback owner

1. Resolve the route on the session's monotonic clock and approve the exact address and port. In the approved acquisition path, explicitly authorize the `ClientBuild` with `LoopbackAuthorization::for_build(&build)`. The library relies on the owner to authorize that descriptor and the route.
2. Call `authorization.begin(&mut resolver, attempt, approved_endpoint, unix_seconds, nonce)`. The resolver checks both the server and epoch, then validates the exact address and port before consuming its one-use preview. A wrong server or epoch leaves the preview available for the approved attempt. The `Opening` uses the descriptor supplied to the authorization call. Supply a fresh nonce and the current Unix time for each attempt. The loopback example supplies deterministic fixture values. Both IPv4 and IPv6 loopback literals are supported. All other destinations and port zero are rejected before socket creation.
3. Pass the resulting `AuthorizedOpening` to `UdpOpening::bind`. The driver binds an ephemeral local port of the corresponding loopback family. Call `opening.poll(attempt, approved_endpoint)` on the serialized owner loop. Each call attempts at most one send and eight receives. There is no background thread or waker. Schedule another turn after `Pending`, including when no packets arrive. The clock must remain monotonic across the resolver, opening and puzzle.
4. On `Ready(Ok(handoff))`, call `handoff.poll_puzzle(round_budget)` for a no-send solution, or consume the handoff with `handoff.into_step4()` before the no-send poll returns `Ready`. The step-4 driver can solve only the puzzle accepted on its own socket. There is no argument for a solution or a response from another exchange, even if the attempt, endpoint and deadline are identical.
5. Call `step4.poll(attempt, approved_endpoint, round_budget, &mut provider)` on the same owner loop until `Ready`. Each call runs at most one cooperative puzzle slice, eight receives and one send. The provider supplies the disposable public point and alpha once when the puzzle finishes. It must follow the freshness and validation contract of `DisposableProvider`. The example uses invented serialization inputs. The driver uses `Response::first` for the initial packet and yields `UdpIssuedResponse` only after a full send within the original deadline.
6. While the same attempt remains active, `issued.poll_replay(attempt, approved_endpoint)` checks up to eight receives, discards other traffic and returns `true` when a replay was sent. To retain initial command traffic, consume `issued` with `issued.into_command_receive(deframer)` and poll the new owner.

Before sending the first hello, echo or step 4, the driver discards queued datagrams until a nonblocking receive reports an empty queue. It defers the send if it uses the turn's receive budget first. A first send that hits backpressure or is interrupted requires a fresh drain on the next turn. Step 4 keeps the single packet offered by `Response::first` across these transient failures. After a completed hello or echo, the driver checks queued replies before retrying the current step. Those retries use the codec's one-second interval. Step 4 has only duplicate-driven replay after a completed send. The original absolute deadline applies throughout. Expiry observed after the send call closes the exchange even if the OS has already accepted the datagram.

The empty-queue observation and the send are separate OS calls. A datagram can arrive between them, and an earlier datagram can reach the queue after the send. Queue ordering cannot establish when the peer produced a packet or authenticate the peer. The socket remains restricted to loopback.

The owner supplies the active attempt and exact approved endpoint on every opening, step-4 and replay poll. A wrong server or epoch returns `Stale`, and a changed address or port returns `Endpoint`. The codecs receive the actual source with the attempt belonging to that socket. The driver receives ordinary UDP datagrams into a full-size buffer. The opening discards packets beyond its size limit and ignores unexpected sources, invalid framing and out-of-order replies. A correctly framed challenge with invalid puzzle parameters returns `Protocol`. Drop the current owner to cancel. Terminal driver errors release the socket.

## Initial command receive

Supply a fresh `InitialCommandDeframer` for the original attempt. It owns the initial packet framing and reassembly rules and must bound its memory and work. Return `Ok(None)` for unrelated traffic or an incomplete command, `Ok(Some(bytes))` when one complete command is ready, or a terminal `Failure`. The driver supplies each eligible UDP datagram whole and treats the deframed command as untrusted bytes. The deframer is called only for datagrams from the exact approved address and port, of 1 to 2,048 bytes, without the Init1 magic prefix. The driver discards out-of-scope datagrams and Init1 packets that did not trigger replay. Complete commands must be 1 to 16,384 bytes. An invalid complete length closes the exchange with `Protocol`. These sizes are local receive budgets. The deframer enforces packet and command framing.

After each successful `receive`, including `Ok(None)`, the driver calls `take_ack` once. The default returns `None`. The deframer may supply one encrypted client-to-server ACK for an accepted command fragment or its exact retransmit. Unrelated or invalid input must leave the ACK slot empty. The 15-byte datagram contains an eight-byte tag, a big-endian 16-bit ACK packet ID, a big-endian 16-bit client ID, the type byte exactly equal to 6, and two encrypted payload bytes. The driver enforces the length through the API and rejects any other type byte with `Protocol`. The deframer owns packet acceptance and ACK construction.

Call `receive.poll(attempt, approved_endpoint, consume)` on the serialized owner loop. Each turn makes at most eight receive calls, including interrupted calls, and attempts at most one send. With no ACK pending, the driver processes the queue in order and checks each datagram for an exact step-3 duplicate before deframing. Only `Response::replay` can select the cached bytes, using an exact step-3 duplicate and its actual source. A replay or ACK send attempt ends socket I/O for the turn. An interrupted or blocked replay needs another exact duplicate. An interrupted or blocked ACK retains its exact bytes and takes the next turn's send slot before any further receive. Every ACK goes to the approved endpoint on the original socket, with the original deadline checked immediately before and after sending. A partial send closes the exchange. Schedule another owner turn on `Pending` and supply the callback for that turn.

Once a complete command is ready and any required ACK has been sent, the driver calls `consume(response, original_attempt, actual_source, command_bytes)` synchronously. This gives the callback the issued `Response` by value and the complete command as a borrow for that call. The integrator can use these inputs for candidate derivation. The callback must perform bounded work. The driver checks the original clock before and after the callback. `Ready(Ok((handoff, output)))` returns the callback result and `UdpCommandHandoff`, which retains the original socket. Call `handoff.check_live(attempt, approved_endpoint)` on subsequent owner turns to enforce scope and the original deadline. Dropping the current owner cancels the exchange. Cancellation, scope errors, I/O failures, terminal deframer or callback errors and observed expiry drop buffered work and close the socket. The callback output is scoped to the same attempt and deadline. Discard it when the handoff closes, including if cancellation becomes pending during a synchronous call.

The socket stays private before, during and after the callback. Outbound operations are limited to step-4 replay and deframer-supplied ACKs. Live traffic and peer authentication require separate work and authorization.

## Verification

```powershell
cargo test --locked --offline -p ts6-session --lib transport::init1 -j 2
cargo check --locked --offline -p ts6-session --features fixtures --example init1_loopback -j 2
cargo clippy --locked --offline -p ts6-session --all-targets -j 2 -- -D warnings
```

The unit tests use an in-memory datagram port and a manual clock. For a separate socket check, the coordinator runs `cargo run --locked --offline -p ts6-session --features fixtures --example init1_loopback -j 2`. The example checks 30 IPv4 loopback exchanges with a synthetic peer. It verifies the full step-4 wire image, the exact replay and the source address of every client datagram against the original local address. Socket evidence covers only loopback behavior with the synthetic peer.
