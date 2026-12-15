# Offline TeamSpeak interoperability checks

The harness runs versioned [synthetic scenarios](fixtures/scenarios.json) against a deterministic mock session and compares the resulting checkpoints with the scenario expectations. TS3 and TS6 use separate profiles with shared core cases. CI also compares the checked-in [sample observations](fixtures/sample-observations.json), which exercise the same comparator and report format. The comparator can read a candidate trace in that format. Live interoperability remains **unverified** in every report.

## Run on Windows or in CI

Use Python 3.11 or later from the repository root. The runner uses the standard library and can run offline without installing a server, client or package. Its commands read checked-in fixtures and, for comparison, a supplied UTF-8 JSON document.

```powershell
python -B -m unittest discover -s qa/tests -v
python -B qa/interop.py replay ts3 | python -B qa/interop.py compare
python -B qa/interop.py replay ts6 | python -B qa/interop.py compare
python -B qa/interop.py sample ts3 | python -B qa/interop.py compare
python -B qa/interop.py sample ts6 | python -B qa/interop.py compare
```

Use a local file to preserve an already sanitized trace for review. PowerShell can write the ASCII subset of UTF-8 emitted by `sample` without requiring a particular PowerShell version.

```powershell
python -B qa/interop.py sample ts6 | Set-Content -Encoding Ascii interop-sample.json
python -B qa/interop.py compare interop-sample.json
```

The last command exits `0` on a complete match, `1` on a snapshot or timing mismatch, and `2` when it rejects input or invocation. Both match outcomes write a JSON report. Mismatches identify the case, checkpoint and field using fixed fixture labels. Rejection writes a fixed message to standard error. Paths, rejected values and exceptions are excluded from the runner's output. A log pipeline should capture the runner's output directly and treat any nonzero exit as failure.

## Controlled lab definitions

For both profiles, reset the mock lab per case. Use one disposable candidate identity, one stock-role peer and one out-of-scope observer. Start the identity in a lobby with access to a separate open voice room. Include a visible locked room and a hidden room. Grant the identity a stable disposable group and permission to use the classic transfer path. Begin with mic and capture closed. Use synthetic markers with no human content. Reset all counters and mock time at the start of each case.

| Profile | Controlled behavior | Independent evidence scope |
| --- | --- | --- |
| `ts3` | Model the legacy direct client path with an Opus voice room and classic file transfer. Configure the mock legacy profile without a negotiated share capability | Core cases and the unsupported media control |
| `ts6` | Repeat the core cases using direct control, voice and classic file paths. Configure a mock announcement and a consent-gated frame source and sink | Repeat each core check. Watch and publish are distinct mock cases. Community storage, other media paths and account services remain unverified |

Each `stimulus` is a list of events in the form `[offset_ms, command, ...arguments]`, with offsets relative to the checkpoint's `at_ms`. The fake clock dispatches queued events through `at_ms + settle_ms`, in scheduling order when times tie. The replay records the time of the last dispatched event and projects the fields listed in `observe` from mock state. The comparator independently checks that snapshot and timestamp against `expect` and the inclusive checkpoint window.

The session mock injects link loss, an old move reply and link restoration. Cancellation releases the reserved slot before the queued setup reply arrives. The chat mock withholds the second acknowledgement, expires the request and injects a duplicate receipt after reconnect. The voice transport applies the required `network_faults` schedule to emitted markers before recording their arrivals at the peer. PTT interruption and capture revocation close their gates before stale input arrives. The classic transfer mock aborts after 64 bytes, retries from byte zero and compares digests of the actual synthetic buffers. TS6 viewing and publishing exercise separate marker paths. The mocks use no sockets, codecs or devices.

| Server generation | Deployment | Synthetic profile | Server build / stock peer / device | Live status |
| --- | --- | --- | --- | --- |
| TS3 | Hosted | `ts3` | Pending / pending / pending | Unverified |
| TS3 | Self-hosted | `ts3` | Pending / pending / pending | Unverified |
| TS6 | Hosted | `ts6` | Pending / pending / pending | Unverified |
| TS6 | Self-hosted | `ts6` | Pending / pending / pending | Unverified |

The rows describe targets for future authorized testing. Before opening a live cell, confirm owner and provider authorization for the client, server, service, software and planned operations. Review the applicable terms and rights, including redistribution rights for any proposed fixture. Use a dedicated private lab and disposable identities. Obtain informed consent from all participants for the specific voice, file, viewing, publishing and network conditions. Use synthetic material and leave recording off. Confirm isolation before simulating disruption, permission changes or participant removal. Stop on unexpected traffic or disclosure. Keep endpoint, credentials, raw logs, captures and actual identity material out of the trace, CI and published artifacts. Follow the project's [trust and release gates](../docs/verification.md) and [private lab requirements](../docs/compatibility.md).

For a future authorized live cell, record approved server and stock builds, configuration, storage mode, codec, role, device/OS/ABI, network profile, candidate SHA and the associated test and issue link in separate reviewed evidence. Establish a stock-to-stock control and verify each claimed result from the peer. Apply the [release gates](../docs/verification.md) independently. Lab renewal, upstream changes and permission or codec changes require retesting the affected cell.

## Candidate observation contract

Export an envelope with `schema` set to integer `1`, `profile` set to `ts3` or `ts6`, and `cases` containing the profile's full case list in catalogue order. Each case holds `case` and an `observations` array in scheduled order. An observation contains `step`, `observed_ms` and `snapshot`. Use the snapshot keys listed for that checkpoint in `expect`. For example, the first observation in the `cancel` case has this shape.

```json
{
  "step": "connecting",
  "observed_ms": 26,
  "snapshot": {"connection": "connecting", "occupied_slots": 1, "mic": "closed"}
}
```

The producer should translate engine snapshots, mock transport counters and independent peer observations into this small schema at the boundary. Record the observation time in integer milliseconds on the same case-relative clock as the stimulus. Derive `epoch` as a relative connection ordinal. Project `room` and `visible_rooms` from the currently authoritative session, excluding stale UI data. Count application chat submissions on the transport port and distinct markers seen by the synthetic peers. Count voice and share frames at their outbound boundary, including stale frames if any escaped. `partial_bytes` counts retained incomplete bytes. Compare payload digests locally to produce `file_matches`. Map all enums to the vocabulary in [the runner](interop.py) before writing the trace. Never reconstruct observations from the expected values, and never substitute an expected value for unavailable evidence.

The comparator does not drive a session, infer permissions, implement faults or read raw operational data. Producers should run the scripted stimuli on an isolated mock or an expressly authorized test adapter and export only the reduced observations. The current timing windows are for deterministic control of the mock clock. Future live runs need independently reviewed live timing windows and evidence, even when they reuse this observation shape.

The reader rejects duplicate JSON keys, unknown or missing required fields, case or step substitutions, out-of-order timestamps, unsupported enum values and files larger than 256 KiB. Integers are bounded nonnegative counters or times through 3,600,000.

Current producers, including `sample` and `replay`, include `restored_ms` and `ready_ms` at `session` / `recovered`. Record when the link returns and when that connection becomes ready on the case clock. Use `null` for a transition that did not occur. A ready snapshot in this shape requires both timestamps in order within the observation interval. The report computes `recovery_ms` as `ready_ms - restored_ms` when both timestamps are available and the recovered snapshot matches. Later events can advance `observed_ms` without increasing recovery time. Reports also include classic file digest equality.

For legacy schema-1 Windows baseline traces, `compare` accepts the `session` / `recovered` observation with exactly `step`, `observed_ms` and `snapshot`. This applies to `ts3` and `ts6`. The report uses `null` for `recovery_ms` and still checks the snapshot and observation window. If either recovery timestamp key is present, both keys are required and the current timestamp rules apply.

The violation metrics use observations at the scripted checkpoints.

- `voice_frames_after_close` counts increases after `ptt_active`, including the first interrupted checkpoint. `share_frames_after_revoke` counts increases after `publishing`, including the first revoked checkpoint, on TS6.
- `extra_chat_attempts` sums attempts above the scripted allowance in each checkpoint interval. The first two intervals allow one submission each. The final interval allows zero. A missing attempt in one interval cannot offset an excess in another.
- `out_of_scope_chat_receipts` counts receipts from the start of the chat case through its final checkpoint.
- `slots_after_cancel` is the highest occupancy observed at `cancelled` or `late_setup_ignored`. Occupancy is measured at each checkpoint and can decrease.

Voice frames, share frames, chat attempts and out-of-scope receipts are cumulative from zero within their respective cases. A decrease at any checkpoint makes the corresponding metric `null` because its total is unknown. Snapshot and timing mismatches are still reported by checkpoint. Metrics describe the supplied trace. Resets or occupancy changes entirely between checkpoints may go unseen.
