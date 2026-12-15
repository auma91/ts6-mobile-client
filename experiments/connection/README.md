# Loopback connection probe for issue #10

This nonshipping workspace takes an already issued Init1 step 4 through one
unconfirmed key agreement on the same loopback socket. Anyone
can forge the opening EAX frames. A replayed license signature can pass the
pin check without binding beta or proving current possession of a key.
**Never release an identity or password, log in or send application traffic
on the strength of this result.**

## Owner contract

1. Obtain consent for the exact build, destination and exchange before
   starting Init1. The session driver can replay the cached step 4 for an
   exact duplicate challenge. Use `Probe::new` for passive command receive.
   Use `Probe::with_acks` only with permission to acknowledge opening
   fragments. Supply the first outbound ACK ID and client ID separately.
   The receiver acknowledges an accepted fragment before checking the pin.
   ACKs establish neither peer identity nor admission. A repeated fragment
   before handoff receives the same ACK bytes. The receiver retires at
   handoff, so it cannot recover loss of the final ACK after that point.
2. Pass the original loopback `UdpIssuedResponse` to [`Probe::new`](connection.rs)
   with the known initial packet ID, both explicit public placeholders,
   an independent canonical P-256 pin and an independently authorized Edwards
   root. There are no defaults, embedded certificates or enrollment path.
3. On the serialized owner, supply one live sampler for the entire exchange.
   Read the active attempt, full endpoint and current Unix seconds each time.
   Return `None` on cancellation, withdrawn consent or uncertainty. Never
   reuse an attempt or cache the initial activation. Drop the probe or
   handoff immediately when cancelled, including between turns.
4. Only poll again after `Pending`. The [UDP receiver](../../crates/session/src/transport/init1/udp/step4/command.rs)
   checks the original binding and monotonic deadline around bounded work.
   One [opening receiver](../command-frames/opening.rs) keeps the fragment
   prefix across turns. Exact repeats do not deliver twice. Any framing
   error, including a gap or invalid tag, terminates this exchange.
   [Agreement](../peer-proof/handshake.rs) consumes the actual response,
   attempt, datagram source and complete command. Every ready result is
   terminal. Never retry ambiguous setup or switch framing modes.
5. Consume `Handoff::with_material` immediately. It checks the held socket,
   live activation and both clocks before and after inspection. The callback
   receives a synchronous borrow for bounded local inspection only. Never
   copy, retain or log the material. A timeout cannot interrupt the callback
   or undo side effects. The socket and candidate cannot be recovered after
   failure. Success also closes the socket at the end of the call.

## Disposable proof inspection

When checking local proof generation, give the original step-4 owner to
`ts6_peer_proof::UdpClientEk::new` before starting the solver. Poll it on
the same owner with the live attempt, destination and bounded puzzle budget.
Keep its one-use key with the issued response across all ACK and receive
turns. Drop both on cancellation or failure. At handoff, consume the key
with `Handoff::inspect_proof` instead of inspecting material. This signs
and checks the candidate public key and beta locally. It never transmits
the proof, authorizes a saved identity or establishes server trust.

The coordinator test checks this path after ACK rollover, cancellation
before proof inspection, and a mismatched key from a different socket
deliberately assigned identical attempt and endpoint labels. Each step 4
also carries a unique local response identity. The proof lab rejects even
a second issuance with identical point and alpha. The final socket deadline
check takes precedence when proof inspection reports an error at expiry.

## Evidence and limits

The [lock](Cargo.lock) resolves 46 registry packages offline. Their checksums
match the union of the [command](../command-frames/Cargo.lock) and
[proof](../peer-proof/Cargo.lock) lab locks. The test-only wire builders
follow the local [session example](../../crates/session/examples/init1_loopback.rs)
and [synthetic agreement fixtures](../peer-proof/agreement_tests.rs).
See the [framing](../command-frames/README.md) and [proof](../peer-proof/README.md)
labs for source notes and limitations.

Run from this directory with cached dependencies in PowerShell.

```powershell
New-Item -ItemType Directory -Force -Path target | Out-Null
$env:TEMP = (Resolve-Path -LiteralPath target).Path
$env:TMP = $env:TEMP
$env:CARGO_TARGET_DIR = $env:TEMP
$env:CARGO_NET_OFFLINE = 'true'
cargo fmt --all -- --check
cargo clippy --offline --locked -j2 --all-targets -- -D warnings
cargo test --offline --locked -j2
```

Formatting and Clippy passed. All three [socket-free tests](tests.rs) passed.
They check scope changes and missing activation, reject bad tags, gaps and
conflicting copies, and drive a signed two-block fixture through duplicate
handling, packet-ID rollover and in-memory agreement. They do not exercise
the UDP driver.

The [coordinator test](tests/loopback.rs) is ignored by default and was
run separately in debug and release.
Only the coordinator should run it with explicit loopback consent.

```powershell
cargo test --offline --locked -j2 --test loopback -- --ignored --exact issued_socket_to_scoped_candidate
```

It uses an IPv4 literal with DNS disabled, ephemeral loopback ports, the
real resolver and UDP opening, a synthetic cookie and challenge, and
`OsDisposable` for step 4. It sends the signed fixture in two initial EAX
frames and checks one-shot handoff, wrong pin, cancellation, changed epoch,
socket and license expiry, including changes during inspection.
The ACK case decrypts both
acknowledgements at the synthetic peer. It verifies the original source
port, both packet counters at rollover and an exact retry after simulated
loss of the first ACK. The passive cases check for unexpected sends.
Neither test path
establishes server interoperability, key confirmation or peer trust.
