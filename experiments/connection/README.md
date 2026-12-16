# Connection probe for issue #10

The nonshipping loopback probe runs a numeric resolver preview, explicit
approval, Init1, opening command ACKs, unconfirmed key agreement and
local disposable proof inspection on one client socket. Anyone
can forge the opening EAX frames. A replayed license signature can pass the
pin check without binding beta or proving current possession of a key.
**Never release an identity or password, log in or send application traffic
on the strength of this result.**

## Direct server address check

Run the socket-free check from the repository root with a synthetic address.

```powershell
'192.0.2.40:9987' | cargo run --example connect --offline --locked -j2 --manifest-path experiments/connection/Cargo.toml -- --check-address
```

`--check-address` must be the only option. Supply one UTF-8 `host:port` or
`[IPv6]:port` on stdin, followed by EOF. The address is limited to 260 bytes,
with an optional final LF or CRLF. The port must be explicit and between 1
and 65535. The check accepts only the address and rejects URLs, userinfo and
extra lines. Loopback modes never read stdin. The check reads no configuration
from files or environment variables and emits only fixed messages.

| Exit | Address check result |
| --- | --- |
| 0 | Valid numeric address with a local resolver preview |
| 6 | Valid server name requiring platform DNS |
| 2 | Invalid input, including a missing or invalid explicit port, or CLI usage error |
| 7 | Unsafe numeric address, including unspecified, broadcast and multicast literals |
| 1 | Input, output or local preview failure |

The check makes no DNS queries and opens no sockets. It establishes no trust,
does not log in and leaves the connection gated pending approval.

## Windows direct name preview

[resolve-address.ps1](resolve-address.ps1) is the foreground owner of a
standalone, synchronous DNS preflight. **It can send a real DNS query.**
Use it only on an approved Windows DNS path. Cargo offline mode applies
only to the build. The Rust example no longer accepts `--resolve-address`.

Build the matching validator from this directory in a trusted checkout on a
fixed local drive. The path from `target` to the executable must have no
junctions or symbolic links.

```powershell
cargo build --offline --locked -j2 --release --example connect --target-dir target
```

The operator must run the system's 64-bit Windows PowerShell 5.1 as the
top-level foreground process with these exact arguments in order,
`-NoLogo -NoProfile -NonInteractive -File <absolute-path-to-resolve-address.ps1>`.
For the direct opening check only, append the exact switch
`-PrepareOpening` after the script path. Use FullLanguage only where
already permitted. No execution policy override, background job, wrapper
that outlives its caller, or other script arguments.
Supply a private stdin pipe with one ASCII name of at least two labels,
an explicit port and EOF, within the offline check's byte and newline limits.
The final root dot is optional. Never put the endpoint on a command line,
in history, files or logs. Do not supply credentials or identity data.

1. The owner uses only `target\release\examples\connect.exe` relative to
   this script. It sends the address to `--check-address` over stdin. It
   requires exit 6, the exact name report and empty stderr. A stopped
   pipeline, failed check or unexpected response cannot authorize DNS.
2. The same PowerShell process imports the system DnsClient module and
   calls `Resolve-DnsName -Type A_AAAA -DnsOnly -NoHostsFile` for the exact
   rooted name. It rejects other owners, aliases and non-answer records.
   It starts no DNS child and performs no SRV, nickname or fallback lookup.
3. The offline `--preview-answers` mode reads the original port, 1 to 16
   records (`1 <IPv4>` or `28 <IPv6>`) and a final dot, each on its own
   LF-terminated line. A malformed, truncated, oversized or unsafe record
   invalidates the entire batch. This includes an IPv6 link-local answer
   in any position because these records carry no interface scope.
   The local resolver previews the first IP with that port and discards it.
   Neither Rust invocation can send to the server, establish trust or log in.

The owner is silent. Normal completion exits 0 for a valid preview or 1
for failure. With `-PrepareOpening` it runs the same DNS and record
checks, then uses `--prepare-opening` in place of `--preview-answers`.
Only an exact blocked-build report, child exit 8 and empty stderr make
the owner return 8. Discard interrupted runs regardless of the host exit code.
Each offline child has a five-second exit wait. Reading stdin, module loading
and foreground DNS can block. Ctrl+C can interrupt the pipeline but cannot
recall a query already submitted to Windows. No detached DNS helper can
survive owner termination. OS caching, logging and upstream recursion are
outside this probe's control.

**Live Windows verification is pending.** Socket-free tests cover the CLI
parser, exact check report and synthetic answer batches. Verify cancellation
during validation, module loading, privacy and actual DNS egress separately
on an authorized host. No server traffic is approved by this preflight.

## Direct opening and the first missing input

The existing synthetic `Flow` rejects a remote IP at resolution. The
[direct entry](direct.rs) takes the selected IP and explicit port from a
completed direct lookup. It has no DNS, socket, identity or microphone
access. To reproduce the executable boundary offline with a documentation
address, run from the repository root in PowerShell.

```powershell
cargo build --locked --offline -j2 --release --manifest-path experiments/connection/Cargo.toml --example connect
@'
import subprocess
exe = 'experiments/connection/target/release/examples/connect.exe'
result = subprocess.run([exe, '--prepare-opening'], input=b'9987\n1 192.0.2.40\n.\n')
print(result.returncode)
'@ | python -IB -
```

For the answer pipe use LF only, including the final newline. Exit 8
means that Rust selected a numeric route but lacks an authorized host
build. The executable has no provider for a signed application build or
independent trust material. It requests neither on stdin. Do not substitute
a stock or mobile fixture tuple on Windows. No hello is transmitted.

The library consumes the preview once. The setup owner must independently
authorize the exact build and the canonical numeric endpoint for this
attempt. Supply the trusted server public key and authorized license root
from independent configuration. Return no activation on withdrawal,
uncertainty or a configuration change. Use fresh OS randomness and the
original monotonic budget. A successful `Direct::begin` produces only the
socket-free Init1 codec. It checks input encodings and host platform.
It cannot prove server possession or validate the source of either key.

The [SDK observation](https://github.com/auma91/ts6-mobile-client/issues/10#issuecomment-7749862413)
establishes a separate TS6 session. Rust still needs a supported build,
independent verification of the current exchange, key confirmation and
authorized identity exchange on the original transport before
[`Login::start`](login.rs). The [connected UDP lab](CHANNEL.md) starts
separately with synthetic setup evidence. Compare welcome, own placement,
visible occupants, mute at entry and acknowledged disconnect individually.
An update after welcome cannot demonstrate muted entry or slot removal.

## Foreground Windows opening and optional disposable exchange

Build the separate [connect-live executable](src/bin/connect-live.rs) in
a controlled checkout. This experimental binary **can send real UDP**.
Keep the example, the PowerShell DNS preflight and the shipping runtime
separate. None launches this executable.

```powershell
cargo build --offline --locked -j2 --release --bin connect-live
```

### Local challenge only

With the owner's authorization for one configured server, the trusted
local launcher can select `--local-challenge` alone. Set
`TS6_LOCAL_BUILD_EPOCH` to the current Unix second **at build time** for
this project's own wire revision. No stock descriptor is involved.
Feed only the complete direct answer batch for that configured host and
port over private redirected stdin, then EOF. Validate the exact rooted
DNS owner and every answer as above. Never pass a name, password, profile
or identity to this mode. It uses only the first destination.
The launcher owns the child in the foreground. If authorization is withdrawn,
terminate the child and discard its result.

This opt-in sends at most one hello and one cookie echo in three seconds
after input. Before each send it discards queued datagrams and stops if the
bounded drain cannot observe an empty queue. It suppresses retry offers and
continues to receive until a challenge or the original deadline. Exit 16
indicates an unauthenticated challenge. Exit 13 indicates timeout. Exit 12
indicates the exchange stopped, including when the drain reached its limit.
The socket closes before solving, proof, login or credential access.
Neither approval hash applies to this operation.

### Disposable opening

For the same one configured route and private input, use the single
`--local-disposable` switch only to opt into solving the public challenge,
sending a fresh disposable public point and acknowledging validated
opening fragments. The same foreground ownership, cancellation and
three-second deadline apply. Exit 17 reports one parsed, untrusted
expansion. No peer enrollment, client proof, saved identity, password or
login follows. Late Init1 packets and pre-key ACKs are ignored and count against the
34-datagram expansion budget. Exit 18 means this budget ran out. Exit
13 indicates deadline expiry. Progress is printed only after closing
the socket, with elapsed time measured before reporting.

### Disposable proof on Windows

Use `--local-clientek` alone for one authorized proof on the configured
route. Set `TS6_LOCAL_BUILD_EPOCH` at build time as for the local challenge.
Pipe the complete direct answer batch followed by the ordered profile
from [profile.rs](profile.rs). Omit the version and signature lines.
If present, revision must match the compiled value. Supply the canonical
server pin and authorized license root independently of the exchange.
Never supply credentials. Keep the launcher in the foreground and
terminate the child if the owner withdraws consent.

Exit 9 means the profile was rejected before opening. Exit 13 means
setup stopped. Exit 19 means the OS accepted the disposable proof and
the socket closed. The client does not wait for an ACK or send clientinit.
This result cannot establish fresh peer possession or authorize login.

### Offline local profile check

Use only `--check-local-profile` with the same private pipe format as
the local exchange. It does no DNS or socket work and reads no approval
receipts or passwords. Exit 0 confirms only that the structure and selected
destination match. Exit 2 means invalid framing, 10 means invalid direct
answers and 9 means profile rejection. For an ordered partial profile,
the first missing build or trust field is identified by name. Output never
includes the submitted values. Success confers no trust or authority.

### Local exchange with an independently verified profile

Use the single `--local-exchange` switch only when the owner explicitly
authorizes the complete operation on the one verified destination,
including sending one disposable client proof and receiving its reply.
The trusted foreground launcher must check that scope before selecting
this mode. Permission for a challenge or disposable opening alone ends
before proof. If permission is absent or unclear, stop before launch.
One grant covering this operation is sufficient. Do not retry or widen
it to another address, login or credential disclosure.

Supply the same direct answer batch followed by the private profile
below over a single private pipe. The launcher must own both inputs. Verify the Windows descriptor,
server public key and license root independently before launching, and
terminate on withdrawal. Use only the authorized configured endpoint.
A mismatch with the selected destination stops before socket creation.

This switch replaces both receipt settings for this operation. It does
not consult either variable or turn incoming bytes into trusted metadata.
It runs the same bounded proof diagnostic as the receipt-based exchange,
including its experimental ACK check. It never sends a password or login,
or grants trust based on the received license or an ACK.

### Diagnostic opening with a profile

1. Independently verify permission, issuer authenticity and Windows version
   for the actual application. Obtain the canonical TS3 server public key
   and the authorized license root independently of the exchange. Use the
   [ordered profile lines](profile.rs) with a single approved numeric
   destination, LF including the last line and no BOM. The revision is
   the opening wire revision. Keep the approved manifest private and outside
   source control. Never use stock metadata or the synthetic examples.
   Version 1 requests no identity work beyond offset zero. For a minimum
   identity level use `ts6-profile-v2` on the first line and append one
   final `identity_level=8` line with the approved digit (0 through 8).
   This changes the receipt. The target cannot change in response to traffic.
2. Provision the approving operator's SHA-256 receipt in the trusted
   launcher's private process environment as `TS6_APPROVED_PROFILE_SHA256`
   (64 lowercase hex digits). It authenticates the exact configuration
   **only by comparison with an independently trusted value**. A hash cannot
   validate an issuer. Never compute the receipt from the incoming pipe.
   An untrusted environment or a missing approval precludes a live attempt.
3. Only after explicit consent for this exchange, run the foreground binary
   once with the sole argument `--approved-opening`. Supply a private
   redirected stdin stream. Send the complete approved address batch
   described above (maximum 16 answers through the final dot and LF), then
   the exact manifest bytes (maximum 1024) and EOF. A preapproved literal
   uses one record. For DNS the owner must first validate every owner,
   type and answer on the approved direct lookup. The original port and
   first address must match the profile exactly. No alternate route,
   credential, nickname, saved identity or private key goes in this input.
4. The [single owner](flow/foreground.rs) samples Unix time and OS entropy,
   adopts one fresh connected socket and keeps one monotonic setup budget.
   After step 4 the IdentityLevel stage works on the same disposable key,
   in batches of up to 64 offsets. It stops on cancellation, deadline,
   changed origin or exhaustion. It cannot trigger a second login attempt.
   Approval covers hello, cookie, disposable step 4, protocol replays and
   pre-key ACKs. Stop the foreground process to cancel. Drop its result on
   interruption. Never detach it or leave it running after withdrawal.
   The library caller can withdraw at a turn boundary. There is no automatic
   retry. Stdin can block before setup begins.

Output contains fixed stages and failure categories. Exits 1 and 2 mean
invocation or framing failed, 8 and 9 mean missing approval or rejected
profile, 10 through 13 mean route, configuration, socket or setup failure.
Exit 14 closes after local proof inspection with **possession unconfirmed**.
There is no authenticated success exit. A matching signature covers a
replayable license. In opening mode the staged packet is discarded.

### Separate approval for one proof

Only with explicit operator consent for the additional disposable proof,
use the sole switch `--approved-exchange`. Keep the exact profile, receipt
and route checks above. The trusted launcher must also independently supply
`TS6_APPROVED_EXCHANGE_SHA256` as 64 lowercase hex digits. This second
receipt covers the ASCII bytes `ts6-disposable-exchange-v1`, one LF and
the 32 **binary** bytes of the approved profile digest, hashed with SHA-256.
It separates authorized operations. Neither digest can authenticate the
issuer, and neither may be self-approved from an incoming stream.

[ProofWait](flow/proof.rs) retains the first unused Command and ACK
positions, original candidate, offset, deadline and UDP socket. ConfirmKey
checks current approval, expiry and scope on each I/O turn. One public
pre-key packet can leave this owner. It contains an ephemeral public key
and a proof from the same disposable step-4 identity. No password, saved
identity, login, chat or voice follows. WouldBlock can defer a write.
Uncertain delivery, ambiguity or withdrawal ends the attempt.

Exit 15 requires a matching first server ACK under the fresh session key.
A public opening tag is insufficient. This checks a protocol hypothesis.
A server that only sends a public ACK or waits for clientinit will fail
closed. This receipt alone establishes neither current possession of the
pinned P-256 signing key nor independent identity approval. The binary
drops the connection before Driver verification or password access.

The public [pre-key framing values](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/crypto/crypt.ts#L42-L44)
and [initial counters](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/src/client/transport/handler.ts#L856)
are protocol parameters observed in the [MIT-licensed reference](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/LICENSE).
They provide no authentication. The coordinator can run the Windows-only
synthetic check with `cargo test --locked --offline --lib same_port_through_opening_and_separately_approved_receipt -- --ignored`.
It exercises both fragment ACKs, separate consent, an independently derived
synthetic server receipt, tampering and socket closure on IPv4 loopback. It cannot demonstrate a real login.

## Coordinator example

Only the coordinator with explicit IPv4 loopback consent should run the
loopback modes of [`connect`](examples/connect.rs). From the repository root,
use cached dependencies and the standalone manifest. Cargo's offline flag
controls dependency access. Each loopback run opens two real ephemeral UDP
sockets on `127.0.0.1`.

```powershell
cargo run --example connect --offline --locked -j2 --manifest-path experiments/connection/Cargo.toml
cargo run --example connect --offline --locked -j2 --manifest-path experiments/connection/Cargo.toml -- --recover
```

Supply at most one option after Cargo's `--`.

| Option | Expected result | Exit |
| --- | --- | --- |
| None | Both ACKs checked and disposable proof inspected locally | 0 |
| `--cancel` | Cancel immediately after client bind, before the first send | 3 |
| `--timeout` | Withhold the cookie until the 250 ms opening deadline | 4 |
| `--recover` | Withhold the first cookie, then approve one fresh epoch and finish inspection | 0 |
| `--wrong-pin` | Check both ACKs and reject the mismatched pin during agreement | 5 |
| Unknown or extra arguments | Print usage without echoing arguments or opening sockets | 2 |

Other flow or fixture failures exit 1. Each ordinary attempt gets five
seconds. An independent 5.5 second limit per attempt covers the synthetic
peer and final ACK wait. The peer checks the preselected client port,
hello, cookie echo, challenge echo and ACKs across packet-ID rollover.
It sends the second signed-command fragment only after checking the first ACK.

The loopback fixture accepts no address, credential, identity, key or payload.
It uses a synthetic build, fixed license time, public per-epoch hello
bytes and [local fixtures](tests/support/mod.rs). Step 4 generates a fresh
disposable key. Only the opening packets and ACKs leave the client socket.
Diagnostics contain fixed categories without addresses, packets or key
material. **Trust remains unconfirmed. No client proof is sent and no
login occurs.** This cannot establish live interoperability.

## Serialized flow

[`flow::Flow`](flow.rs) owns the full exchange independently of the example.
Supply an unused `Attempt`, a shared monotonic `Clock`, a millisecond budget
and `Config` with independently selected build, pin, root and framing inputs.
Only `127.0.0.1` with a nonzero port is accepted. The resolver has no DNS
provider capable of issuing a query. The `active` callback samples the current
attempt, endpoint and Unix seconds on demand. Return `None` on uncertainty
or withdrawal. The separate `approve` callback must check the exact preview
and consent for this build, step 4, challenge replays and ACKs before
returning a fresh four-byte nonce. Use OS randomness outside synthetic tests.

Poll on one serialized owner. Each turn advances at most one stage.
`UdpOpening` hands its socket to `UdpClientEk` with eight puzzle rounds
per turn. `Probe::with_acks` consumes the issued response and keeps the
matching key beside it until `Handoff::inspect_proof` consumes both.
The UDP drivers bound a turn to eight receives and one send. Schedule the
next turn after `Pending` using `poll_after()` (up to 2 ms, capped by the
remaining budget). A single absolute deadline covers preview through
inspection, capped at the session's 30 seconds. Keep callbacks bounded.
Synchronous work can be checked for expiry but cannot be interrupted.

Call `cancel()` between turns or drop the flow to release the socket and
any key immediately. Every `Ready` ends the attempt. Only socket loss
and timeout allow explicit `retry(timeout_ms)`. It increments the epoch
without wrapping and restarts at preview with a new budget. Activate the
returned attempt before polling again. No previous approval, socket, key
or response carries forward. Pin, protocol, scope and consent failures
cannot restart this flow.

## Lower-level probe contract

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

The [lock](Cargo.lock) resolves 47 registry packages offline. Their checksums
match the union of the [command](../command-frames/Cargo.lock) and
[proof](../peer-proof/Cargo.lock) lab locks. The synthetic wire builders
follow the local [session example](../../crates/session/examples/init1_loopback.rs)
and [synthetic agreement fixtures](../peer-proof/agreement_tests.rs).
See the [framing](../command-frames/README.md) and [proof](../peer-proof/README.md)
labs for source notes and limitations.

Run from this directory with cached dependencies in PowerShell.

```powershell
New-Item -ItemType Directory -Force -Path target/tmp | Out-Null
$env:TEMP = (Resolve-Path -LiteralPath target/tmp).Path
$env:TMP = $env:TEMP
$env:TMPDIR = $env:TEMP
$env:CARGO_TARGET_DIR = (Resolve-Path -LiteralPath target).Path
$env:CARGO_NET_OFFLINE = 'true'
cargo fmt --all -- --check
cargo clippy --offline --locked -j2 --all-targets -- -D warnings
cargo build --offline --locked -j2 --example connect
cargo test --offline --locked -j2 --all-targets --no-run
cargo test --offline --locked -j2 --lib
cargo test --offline --locked -j2 --example connect -- --skip connection_modes
```

The [socket-free owner tests](flow_tests.rs) stop before socket acquisition
and cover preview approval, withdrawal, cancellation, deadline accounting,
route restrictions, retry eligibility, stale activation and epoch exhaustion.
The [other library tests](tests.rs) verify ACK tags and counters, check
scope changes and missing activation, reject bad tags, gaps and conflicting
copies, and drive a signed two-block fixture through duplicate handling,
packet-ID rollover and in-memory agreement.

Only the coordinator should run the ignored socket tests with explicit
loopback consent. The example test checks all five modes. The
[UDP tests](tests/loopback.rs) include port release after cancellation,
drop and timeout.

```powershell
cargo test --offline --locked -j2 --example connect -- --ignored --exact connection_modes
cargo test --offline --locked -j2 --test loopback -- --ignored
```

The lower-level probe test uses an IPv4 literal with DNS disabled, ephemeral
loopback ports, the real resolver and UDP opening, a synthetic cookie and
challenge, and `OsDisposable` or `UdpClientEk` for step 4.
It sends the signed fixture in two initial EAX
frames and checks one-shot handoff, wrong pin, cancellation, changed epoch,
socket and license expiry, including changes during inspection.
The ACK case decrypts both acknowledgements at the synthetic peer.
It verifies the original source
port, both packet counters at rollover and an exact retry after simulated
loss of the first ACK. The passive cases check for unexpected sends.
These tests cannot establish server interoperability, key confirmation
or peer trust.
