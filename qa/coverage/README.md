# Stock-peer coverage inventory

[Issue #9](https://github.com/auma91/ts6-mobile-client/issues/9) preparation. [The inventory](inventory.json) is a plan for TS3 and TS6 across hosted and self-hosted servers. Each operation defines the expected positive and negative outcomes, role profile and comparison path. All four live cells are untested. The [synthetic replay](../README.md) exercises separate mock cases.

Use Python 3.11 or later from the repository root.

```powershell
python -B qa/coverage/inventory.py
python -B -m unittest discover -s qa/coverage -v
'{"schema":2,"pairs":[],"results":[]}' | python -B qa/coverage/inventory.py check-evidence
```

The validator uses the standard library. `check-evidence` reads UTF-8 JSON from standard input and returns `0` for a valid document or `2` for a rejected document. It validates the supplied structure and comparison rules. Reviewers inspect the referenced evidence and apply the [release gates](../../docs/verification.md).

## Future stock observations

1. In an authorized lab, reconcile the plan with actual stock menus, settings, context actions, keyboard actions, account states and release changes. Record the installed builds and what each role can reach. Keep a previous passing build pair for regression. The TS3 and TS6 tags select planned target cells and express no capability verdict. Extend them if the stock survey establishes a broader target.
2. Run the stock control first, then each applicable candidate lane on the same server build and setup, network profile, permissions and synthetic media. Verify the named role and confirmed outcome at both endpoints, including an out-of-scope witness for privacy cases and reconnect checks where listed. In a local comparison, observe the client and use the comparable stock workflow. Each positive and negative case covers all variations in its expected outcome.
3. Keep reviewed, redacted evidence separately. Map the numeric references to the lab setup, network profile, device record, test run and reviewed artifact with its issue or CI link. The artifact records steps, expected and observed results at each endpoint, failures and gate-specific measurements. For a limitation, include the external dependency, observed failure, alternatives and retest trigger. Keep endpoint information, identities, credentials, participant content, raw logs, captures and artifact URLs out of the JSON. Use the [private lab requirements](../../docs/compatibility.md) for any later testing.

| Path | Required comparisons |
| --- | --- |
| `peer` | `stock-to-stock`, `stock-to-mobile`, `mobile-to-stock`, `mobile-to-mobile` |
| `watch` | `stock-to-stock`, `stock-to-mobile`, `mobile-to-mobile` |
| `publish` | `stock-to-stock`, `mobile-to-stock`, `mobile-to-mobile` |
| `local` | `stock-local`, `mobile-local` |

The left side supplies the source and the right side the recipient. For media, use the publisher and viewer in that order. For shared state, use the initiating client and the second client that observes the change. Local lanes use the source device. Use disposable identities for the ordered roles on each case. Represent the outside-audience witness separately in the reviewed artifact.

For direct calls, use two signed-in peers to test declining and ending while ringing. Record unavailable-recipient and signed-out-caller checks as separate operations with their own stock controls.

For `account_sync`, check revocation with both devices still signed in and reachable. Use `account_sync_sign_out` for a separate source sign-out check while the second device stays signed in and reachable. Verified rows for both operations require myTeamSpeak, distinct device references for the two endpoints in the lane and their own stock controls for mobile comparisons. Record local state, second-device reachability and the unrelated witness in the reviewed artifact.

The mandatory `voice_codec` baseline requires `opus-voice` or `opus-music` for a verified positive exchange. Use `voice_codec_additional` for each claimed Speex or CELT channel codec. Record a separate pair with the named codec and use that pair's stock control for the same operation and case.

## Reduced evidence format

The evidence envelope has `schema` set to `2` and arrays `pairs` and `results`. Version 2 introduces partial mobile endpoint records and requires a stock disposition for every mobile external limitation. The checked-in plan uses its own schema version and has no evidence records. Use assigned integer IDs from 1 through 999,999,999 for references, scoped to the reviewed evidence set.

| Record | Required fields |
| --- | --- |
| Pair | `id`, `servers`, `network`, `service`, `stock`, `mobile`. `servers` lists one or two server records. The first server selects the matrix cell. `service` is `none`, `myteamspeak` or `communities`. `stock` requires `source` and `recipient` endpoints. `mobile` may be `null` when both endpoints are unknown. When either is known, provide both keys and use `null` for the unknown endpoint. |
| Server | `cell`, `build`, `os`, `os_build`, `configuration`, `codec`, `storage`. Use the exact build, OS and codec, plus a configuration reference for the lab target and its settings. Use `null` for both server OS fields if a hosted provider withholds this information. Use `none`, `classic`, `community` or `both` for storage. Multi-server verification requires two distinct `configuration` IDs. |
| Endpoint | `build`, `os`, `os_build`, `abi`, `device`. Mobile also requires the full checkout SHA in `revision`. `device` refers to an assigned record for the test device, which includes its model. Two distinct devices of the same model have distinct references. Record the actual binaries and OS builds. Build fields accept numeric releases, numeric alpha/beta/RC qualifiers and numeric build suffixes. OS build fields accept numeric versions and supported structured platform build suffixes. Use the reviewed artifact for any additional build details. |
| Result | `pair`, `operation`, `case`, `direction`, `status`, `evidence`, `reason`. Each pair, operation, case and direction has at most one result. An omitted result leaves its case and direction open. |
| Observation | `run`, `artifact`, `roles`, `actor` and, for peer lanes, `peer`. The role list must match the selected case. Use `matched`, `mismatch`, `limited` or `unavailable` for the peer. The peer verdict covers the intended result and out-of-scope witness checks where applicable. |

Build and OS build fields reject four consecutive dotted numeric components in the IPv4 octet range, including within a longer version or before a qualifier. Keep additional version details in the reviewed artifact.

| Status | Evidence and reason |
| --- | --- |
| `untested` | The default for missing results. An explicit row uses `null` for evidence and reason. |
| `unimplemented` | The mobile client implementation is missing. Evidence is `null` and reason is `client_gap`. |
| `blocked` | Testing could not proceed. The result stays open, evidence is `null` and reason is one of the [blocker codes](inventory.py). The `stock_control` blocker is available only to mobile rows. |
| `verified_equivalent` | The actor and any required peer match the case outcome. Reason is `null`. A mobile result requires the passing stock control for the same pair, operation and case. |
| `verified_mobile_adaptation` | The native action preserves the same user outcome. Uses the same evidence and exact stock control as equivalence. |
| `unsupported_external` | An observed external dependency prevents the workflow. The actor is `limited`. The reason has `dependency`, `alternative` and `retest` using the controlled codes in the validator. The artifact must show the actual constraint and the tried alternative. A mobile row requires a `verified_equivalent` stock row, an observed stock limitation with the same dependency, or an explicitly blocked stock row for the same pair, operation and case. The `stock_control` alternative is available only to a mobile row with a `verified_equivalent` stock row. |
| `defect` | Evidence contains an actor or peer `mismatch`. Reason is `null` and the reviewed artifact describes the defect. |

Mobile rows may leave required mobile endpoints unknown for `unimplemented` or for `blocked` with reason `hardware`. Both stay open. All observed mobile rows require the actual mobile endpoint for each mobile side of the lane. Use the mobile source for `mobile-local`.

An expected access denial can pass the negative case once the actor and peer both match the expected behavior. A missing implementation or unavailable lab keeps work open. Close a compatibility claim only for the documented pair, case and direction. Complete both cases and all applicable lanes for operation coverage. Reopen affected results when a build, permission, service, codec or other relevant condition changes.
