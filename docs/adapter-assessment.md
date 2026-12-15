# Alternative client adapter assessment

The [Rust opening exchange](init1.md) tests the initial datagrams against a synthetic peer. The following restrictions on live paths remain in effect.

The [first protocol assessment](protocol-provenance.md) blocked the ReSpeak pin.
This follow-up applies [ADR 4](architecture.md#adr-4--direct-compatibility-with-a-replaceable-adapter)
to an independently maintained Rust candidate. Keep both candidates out of the
runtime and leave all live TS3 and TS6 cells unverified.

## Source comparison on 2026-12-14

The [TeamSpeak SDK distinction](https://support.teamspeak.com/hc/en-us/articles/360002711618-What-is-the-difference-between-the-TeamSpeak-3-SDK-and-the-TeamSpeak-3-Plugin-SDK)
rules out the SDK as evidence for joining existing TeamSpeak 3 servers. The plugin
SDK extends a running TeamSpeak client. Neither establishes a mobile full-client path.

[tsclient-rs 0.4.0](https://docs.rs/crate/tsclient-rs/0.4.0) describes a Rust port of
teamspeak-js. Its [MIT license](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/LICENSE)
covers the author's stated grant. The grant alone does not establish the origins or
permitted use of every embedded value. Keep signature material out of the client.

The [registry entry](https://index.crates.io/ts/cl/tsclient-rs) and
[archive](https://static.crates.io/crates/tsclient-rs/tsclient-rs-0.4.0.crate)
agreed on SHA-256
`30db7f5529df0b7100588ff3d83816201cfa6093f52733a9989f1584b05169e0`.
The archive reports commit `ab7a371cf9827f1c2bab89ab27eea1abbc1381c3` and a dirty tree.
The tagged manifest says 0.0.0. The [publish workflow](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/.github/workflows/publish.yml#L38-L42)
updates that version from the tag and permits a dirty build. This explains a version
difference without proving what else changed. Compare the eight named files below
byte for byte against that commit before relying on the observations.

- `LICENSE`, `README.md`, `src/types.rs` and `src/handshake/mod.rs` matched.
- `src/discovery.rs`, `src/client/commands.rs` `src/transfer.rs` and `src/client/reconnect.rs` matched.

The comparison read registry bytes in memory. No library code was built or executed.
Dependency closure, notices and target builds remain unverified.

## Decisions at the Rust boundary

| Area | Source observation | Required before any live session |
| --- | --- | --- |
| Client identification | Empty or missing fields fall back to [bundled version, platform and signature values](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/handshake/mod.rs#L15-L54). The [initialization packet](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/handshake/mod.rs#L174-L202) derives a stable hardware field from the client public key. | Require an authorized, truthful identification path with no fallback. Review the stable identifier and prohibit presentation of a saved identity or proof to an unverified peer. Verify password disclosure separately. |
| Discovery | [Options](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/types.rs#L2356-L2375) accept an injected resolver. The [default path](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/discovery.rs#L321-L349) considers nickname resolution, SRV and TSDNS. | Use only a previously approved numeric destination from the project resolver. Demonstrate zero unapproved queries, secondary connections or retries. |
| Classic files | [Data methods](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/client/commands.rs#L1235-L1271) take a host and transfer information. [Opening the transfer](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/transfer.rs#L308-L332) dials and writes a key inside one operation. | Keep those helpers unavailable. Bind approval to the pending operation before dialing and check the connected endpoint before allowing a token write. Verify both directions and revocation with the offline observer. |
| Lifetime | The candidate has [connection task ownership](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/client/reconnect.rs#L22-L43) and [cancellation handling](https://github.com/Dr1mH4X/tsclient-rs/blob/ab7a371cf9827f1c2bab89ab27eea1abbc1381c3/src/client/reconnect.rs#L124-L153). | Only the Rust session may schedule retries. Disable adapter reconnects. Apply the full [lifetime checks](protocol-provenance.md#cancellation-and-exit-evidence) offline. Use a controlled clock to cancel during setup and backoff. Keep automatic identity upgrades disabled. From Ready or after admission, attempt quit on the open session socket before releasing it. Poll until completion or the recorded deadline, then release resources and join all owned work. Repeat close. Require zero remaining workers, tasks, timers or sockets, no new dial and no late events. Verify peer slot release in the authorized lab. Run the 30-cycle lab check only after all earlier gates clear. |

## Next decision

First seek a documented route for truthful client identification and permission to
use the required material. An upstream change could expose a pre-disclosure trust
decision and remove fallback identification from the build. Reassess the complete
source and dependency set before adopting any such revision. A new implementation
also needs a cleared specification and proof that servers accept the project's own
identification. Keep the current direct transport port, fixture-only tests and
[compatibility matrix](compatibility.md) while these questions remain open.
