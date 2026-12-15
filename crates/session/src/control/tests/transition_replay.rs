use super::*;
use std::collections::BTreeMap;

const V3: &str = include_str!("../../../../../fixtures/session-v3.tsv");
const V4: &str = include_str!("../../../../../fixtures/session-v4.tsv");
const V5: &str = include_str!("../../../../../fixtures/session-v5.tsv");
const V6: &str = include_str!("../../../../../fixtures/session-v6.tsv");

fn drain(client: &Client, mut cursor: Cursor, projection: PermissionProjection) -> String {
    let final_state = client.snapshot();
    if client.next_batch(cursor, 1) == Batch::Resync {
        assert!(
            cursor.context != final_state.context
                || (projection.includes_outcomes()
                    && final_state.revision - cursor.revision > HISTORY as u64)
        );
        return "resync".into();
    }

    let mut deltas = Vec::new();
    while cursor.revision < final_state.revision {
        let Batch::Delta { from, to, changes } = client.next_batch(cursor, 1) else {
            panic!("missing delta after {cursor:?}");
        };
        assert_eq!(from, cursor);
        assert_eq!(to.revision, from.revision + 1);
        assert_eq!(to.context, from.context);
        let [change] = changes.as_slice() else {
            panic!("expected one delta for {from:?} to {to:?}");
        };
        if to == final_state.cursor() {
            assert_eq!(change.view, final_state.view);
            assert_eq!(change.tree_revision, final_state.tree_revision);
        }
        let fields = project(change.view, change.tree_revision, projection);
        deltas.push(format!("{}~{}", to.revision, fields.join("~")));
        cursor = to;
    }
    assert_eq!(cursor, final_state.cursor());
    assert_eq!(
        client.next_batch(cursor, 1),
        Batch::Delta {
            from: cursor,
            to: cursor,
            changes: Vec::new(),
        }
    );
    if deltas.is_empty() {
        "-".into()
    } else {
        deltas.join("|")
    }
}

fn capability_update(channel: ChannelId, scenario: u64) -> Update {
    use Capability::{Available, Denied, Unsupported};
    use DenialReason::{InsufficientTalkPower, PermissionMissing};
    use Evidence::{Negotiation, ServerPermissions, Synthetic};
    use UnsupportedReason::ServerFeatureUnavailable;

    let (talk, broadcast) = match scenario {
        0 => (
            Denied(InsufficientTalkPower, ServerPermissions),
            Unsupported(ServerFeatureUnavailable, Negotiation),
        ),
        1 => (Available(Synthetic), Available(Negotiation)),
        2 => (Available(ServerPermissions), Available(Negotiation)),
        3 => (
            Denied(InsufficientTalkPower, ServerPermissions),
            Denied(PermissionMissing, ServerPermissions),
        ),
        4 => (
            Denied(PermissionMissing, ServerPermissions),
            Denied(PermissionMissing, ServerPermissions),
        ),
        _ => panic!("unknown capability scenario {scenario}"),
    };
    Update::Permissions(channel, Permissions { talk, broadcast })
}

pub(super) struct Replay {
    pub(super) client: Client,
    // TSV epochs name the original connection, including for late observations.
    contexts: BTreeMap<u64, Context>,
    registrations: BTreeMap<(u64, u64), AudioCapture>,
}

impl Replay {
    pub(super) fn new() -> Self {
        let (client, scope) = open();
        Self {
            client,
            contexts: BTreeMap::from([(scope.epoch.get(), scope)]),
            registrations: BTreeMap::new(),
        }
    }

    pub(super) fn apply(
        &mut self,
        epoch: u64,
        action: &str,
        a: u64,
        b: u64,
    ) -> Result<String, Error> {
        let client = &mut self.client;
        if action == "ready" {
            client.reconnect(context(epoch), id(a), &keys())?;
            self.contexts.insert(epoch, client.snapshot().context);
            return Ok("-".into());
        }
        let scope = self.contexts[&epoch];
        match action {
            "deny_move" | "duplicate_denial" => {
                let reason = match b {
                    1 => MoveDenial::Full,
                    2 => MoveDenial::PasswordRequired,
                    3 => MoveDenial::PasswordRejected,
                    4 => MoveDenial::PermissionMissing,
                    5 => MoveDenial::Unspecified,
                    _ => panic!("unknown move denial {b}"),
                };
                let sequence = if action == "duplicate_denial" {
                    client.sequence
                } else {
                    client.sequence + 1
                };
                client.update(scope, sequence, Update::MoveDenied(id(a), reason))
            }
            "broadcast_complete" => {
                let outcome = match b {
                    1 => BroadcastOutcome::Started,
                    2 => BroadcastOutcome::Canceled,
                    3 => BroadcastOutcome::Failed,
                    _ => panic!("unknown broadcast outcome {b}"),
                };
                client.update(
                    scope,
                    client.sequence + 1,
                    Update::BroadcastCompleted(id(a), outcome),
                )
            }
            "stop" => client.submit(scope.command(a, Intent::StopShare)),
            "old_schema" => client.submit(Command {
                schema: b.try_into().unwrap(),
                ..scope.command(a, choose_source(client))
            }),
            "overflow" => {
                for _ in 0..a {
                    client.interrupt();
                }
                Ok(())
            }
            "ack_receipt" => client.acknowledge_receipt(ReceiptId {
                context: scope,
                request: id(a),
            }),
            "elapse" => {
                client.clock.advance(a);
                Ok(())
            }
            "forced" => client.update(scope, client.sequence + 1, Update::Placement(id(a))),
            "capabilities" => {
                client.update(scope, client.sequence + 1, capability_update(id(a), b))
            }
            "press" => {
                let previous = client.audio.registration();
                input(client, scope, action, a, b)?;
                let registration = client.audio.registration().unwrap();
                assert_eq!(registration.context, scope);
                if let Some(previous) = previous {
                    assert_eq!(registration, previous, "press restarted open capture");
                } else {
                    assert!(!self.registrations.values().any(|&old| old == registration));
                    assert_eq!(self.registrations.insert((epoch, a), registration), None);
                }
                Ok(())
            }
            "sample" => {
                let probe = if client
                    .audio
                    .capture(self.registrations[&(epoch, a)], b.try_into().unwrap())
                {
                    "queued"
                } else {
                    "dropped"
                };
                return Ok(probe.into());
            }
            "take" => {
                return Ok(client
                    .take_mock_sample(self.registrations[&(epoch, a)])
                    .map_or_else(|| "empty".into(), |sample| sample.to_string()));
            }
            _ => input(client, scope, action, a, b),
        }
        .map(|()| "-".into())
    }
}

fn replay(version: u8, vectors: &str, mut projection: PermissionProjection) -> Vec<String> {
    let mut replay = Replay::new();
    let mut trace = Vec::new();
    for (index, row) in vectors.lines().skip(1).enumerate() {
        let f: Vec<_> = row.split('\t').collect();
        assert_eq!(f.len(), if version >= 5 { 21 } else { 19 });
        let number = |column: usize| f[column].parse::<u64>().unwrap();
        let (epoch, action, a, b) = (number(0), f[1], number(2), number(3));
        let cursor = replay.client.snapshot().cursor();
        let result = if index == 0 {
            assert_eq!((epoch, action, a, b), (7, "ready", 10, 0));
            Ok("-".into())
        } else {
            replay.apply(epoch, action, a, b)
        };
        let (error, probe) =
            result.map_or_else(|error| (error as u16, "-".into()), |probe| (0, probe));
        let snapshot = encode(&replay.client, error, projection);
        let deltas = drain(&replay.client, cursor, projection);
        if let PermissionProjection::ReportedOutcomes(_) = projection {
            projection = PermissionProjection::ReportedOutcomes(
                projection.broadcast_result(replay.client.snapshot().view),
            );
        }
        let actual = format!("{snapshot}\t{probe}\t{deltas}");
        assert_eq!(actual, f[4..].join("\t"), "line {} {action}", index + 2);
        println!("TS6\t{version}\t{actual}");
        trace.push(actual);
    }
    assert!(replay.client.transport.queued.is_empty());
    trace
}

#[test]
fn replay_v3_checks_ordered_transitions_and_callback_registrations() {
    let first = replay(3, V3, PermissionProjection::Legacy);
    assert_eq!(first.len(), 50);
    assert_eq!(first, replay(3, V3, PermissionProjection::Legacy));
}

#[test]
fn replay_v4_checks_capability_reasons_and_evidence() {
    let first = replay(4, V4, PermissionProjection::WithEvidence);
    assert_eq!(first.len(), 24);
    assert_eq!(first, replay(4, V4, PermissionProjection::WithEvidence));
}

#[test]
fn replay_v5_checks_request_outcomes_through_resync() {
    let first = replay(5, V5, PermissionProjection::ReportedOutcomes(None));
    assert_eq!(first.len(), 52);
    assert_eq!(
        first,
        replay(5, V5, PermissionProjection::ReportedOutcomes(None))
    );
}

#[test]
fn replay_v6_recovers_broadcast_receipts_through_resync_and_reconnect() {
    let first = replay(6, V6, PermissionProjection::RecoverableOutcomes);
    assert_eq!(first.len(), 41);
    assert_eq!(
        first,
        replay(6, V6, PermissionProjection::RecoverableOutcomes)
    );
}

#[test]
fn replay_v3_idempotent_press_preserves_registration_and_samples() {
    let mut replay = Replay::new();
    replay.apply(7, "permissions", 10, 2).unwrap();
    replay.apply(7, "allow", 1, 0).unwrap();
    replay.apply(7, "press", 1, 0).unwrap();
    assert_eq!(replay.apply(7, "sample", 1, 42).unwrap(), "queued");

    let before = replay.client.snapshot();
    replay.apply(7, "press", 2, 0).unwrap();
    assert_eq!(replay.client.snapshot(), before);
    assert_eq!(
        drain(
            &replay.client,
            before.cursor(),
            PermissionProjection::Legacy
        ),
        "-"
    );
    assert_eq!(replay.registrations.len(), 1);
    assert_eq!(replay.apply(7, "take", 1, 0).unwrap(), "42");
    assert_eq!(replay.apply(7, "sample", 1, 43).unwrap(), "queued");
    assert_eq!(replay.apply(7, "take", 1, 0).unwrap(), "43");
}

#[test]
fn replay_v3_request_ids_can_repeat_across_epochs() {
    let mut replay = Replay::new();
    replay.apply(7, "permissions", 10, 2).unwrap();
    replay.apply(7, "allow", 1, 0).unwrap();
    replay.apply(7, "press", 1, 0).unwrap();
    assert_eq!(replay.apply(7, "sample", 1, 42).unwrap(), "queued");

    replay.apply(7, "lost", 0, 0).unwrap();
    replay.apply(8, "ready", 10, 0).unwrap();
    replay.apply(8, "permissions", 10, 2).unwrap();
    replay.apply(8, "allow", 1, 0).unwrap();
    replay.apply(8, "press", 1, 0).unwrap();
    assert_eq!(replay.apply(8, "take", 1, 0).unwrap(), "empty");
    assert_eq!(replay.apply(8, "sample", 1, 43).unwrap(), "queued");
    assert_eq!(replay.apply(7, "sample", 1, 99).unwrap(), "dropped");
    assert_eq!(replay.apply(7, "take", 1, 0).unwrap(), "empty");
    assert_eq!(replay.apply(8, "take", 1, 0).unwrap(), "43");
}
