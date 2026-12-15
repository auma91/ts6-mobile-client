use super::*;
use crate::ports::mock::*;
use std::{cell::RefCell, rc::Rc};

mod transition_replay;

const VECTORS: &str = include_str!("../../../../fixtures/session-v2.tsv");
const AVAILABLE: Capability = Capability::Available(Evidence::Synthetic);
const DENIED: Capability = Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);
const UNSUPPORTED: Capability = Capability::Unsupported(
    UnsupportedReason::ServerFeatureUnavailable,
    Evidence::Synthetic,
);
type Client = Control<MockTransport, MockAudio, FakeClock>;

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

#[test]
fn generation_exhaustion_never_reissues_a_value() {
    let last = AtomicU64::new(u64::MAX - 1);
    assert_eq!(next_generation(&last), Ok(u64::MAX));
    assert_eq!(next_generation(&last), Err(Error::Busy));
    assert_eq!(next_generation(&last), Err(Error::Busy));
}

fn context(epoch: u64) -> Context {
    Context::new(id(60), id(90), id(epoch))
}
fn keys() -> MockKey {
    MockKey {
        server: id(60),
        identity: id(90),
        locked: false,
    }
}
fn open() -> (Client, Context) {
    let client = Client::ready(
        context(7),
        id(10),
        &keys(),
        MockTransport::default(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let scope = client.snapshot().context;
    (client, scope)
}

impl Context {
    fn command(self, n: u64, intent: Intent) -> Command {
        Command {
            schema: SCHEMA,
            context: self,
            id: id(n),
            intent,
        }
    }
}

fn press(client: &Client) -> Intent {
    Intent::Press(client.snapshot().view.capture_generation)
}

fn choose_source(client: &Client) -> Intent {
    Intent::ChooseSource(client.snapshot().view.capture_generation)
}

fn rooms() -> [Room; 3] {
    [
        Room {
            id: id(10),
            parent: None,
            locked: false,
            visible: Some(0),
        },
        Room {
            id: id(20),
            parent: Some(id(10)),
            locked: true,
            visible: None,
        },
        Room {
            id: id(30),
            parent: Some(id(10)),
            locked: false,
            visible: Some(1000),
        },
    ]
}

fn input(
    client: &mut Client,
    event_context: Context,
    action: &str,
    a: u64,
    b: u64,
) -> Result<(), Error> {
    let sequence = client.sequence + 1;
    let event = |client: &mut Client, update| client.update(event_context, sequence, update);
    let submit = |client: &mut Client, intent| client.submit(event_context.command(a, intent));
    match action {
        "tree" => client.replace_tree(event_context, sequence, &rooms()),
        "duplicate_tree" => client.replace_tree(event_context, sequence - 1, &rooms()),
        "permissions" => {
            let (talk, broadcast) = match b {
                0 => (DENIED, DENIED),
                1 => (AVAILABLE, UNSUPPORTED),
                2 => (AVAILABLE, AVAILABLE),
                _ => panic!(),
            };
            event(
                client,
                Update::Permissions(id(a), Permissions { talk, broadcast }),
            )
        }
        "allow" => event(client, Update::MicPermission(a == 1)),
        "press" => submit(client, press(client)),
        "release" => submit(client, Intent::Release),
        "interrupt" => {
            client.interrupt();
            Ok(())
        }
        "choose" => submit(client, choose_source(client)),
        "broadcast" => event(client, Update::BroadcastResult(id(a), b == 1)),
        "move" => submit(client, Intent::Move(id(b))),
        "send" => submit(
            client,
            Intent::Send {
                target: Target::Channel(id(b)),
                draft: id(a),
            },
        ),
        "transfer" => submit(
            client,
            Intent::Transfer {
                channel: id(b),
                file: id(a),
            },
        ),
        "abort" => submit(client, Intent::Abort(id(b))),
        "ack" => {
            // The legacy positive move vector encodes both authoritative facts.
            let update = match client.pending_move() {
                Some((request, target)) if request == id(a) && b == 1 => {
                    Update::MoveConfirmed(request, target)
                }
                _ => Update::Ack(id(a), b == 1),
            };
            event(client, update)
        }
        "tick" => {
            client.advance(a);
            Ok(())
        }
        "lost" => event(client, Update::Lost),
        "close" => {
            client.close();
            Ok(())
        }
        _ => panic!("unknown action {action}"),
    }
}

fn legacy_capability(c: Capability) -> char {
    match c {
        Capability::Unknown => '?',
        Capability::Available(_) => '+',
        Capability::Denied(..) => '!',
        Capability::Unsupported(..) => 'x',
    }
}

#[derive(Clone, Copy)]
enum PermissionProjection {
    Legacy,
    WithEvidence,
    ReportedOutcomes(Option<BroadcastReceipt>),
    RecoverableOutcomes,
}

impl PermissionProjection {
    fn encode(self, permissions: Permissions) -> String {
        let Permissions { talk, broadcast } = permissions;
        match self {
            Self::Legacy => format!(
                "{}{}",
                legacy_capability(talk),
                legacy_capability(broadcast)
            ),
            Self::WithEvidence | Self::ReportedOutcomes(_) | Self::RecoverableOutcomes => format!(
                "{},{}",
                encode_capability(talk),
                encode_capability(broadcast)
            ),
        }
    }

    fn includes_outcomes(self) -> bool {
        matches!(self, Self::ReportedOutcomes(_) | Self::RecoverableOutcomes)
    }

    fn broadcast_result(self, view: View) -> Option<BroadcastReceipt> {
        if let Self::ReportedOutcomes(previous) = self {
            // Schema 4 exposed only callbacks, keeping the last one through interruptions.
            view.broadcast_result
                .filter(|result| result.outcome != BroadcastOutcome::Interrupted)
                .or(previous)
        } else {
            view.broadcast_result
        }
    }
}

fn encode_capability(capability: Capability) -> String {
    match capability {
        Capability::Unknown => "?".into(),
        Capability::Available(evidence) => format!("+:{}", evidence as u16),
        Capability::Denied(reason, evidence) => format!("!:{}:{}", reason as u16, evidence as u16),
        Capability::Unsupported(reason, evidence) => {
            format!("x:{}:{}", reason as u16, evidence as u16)
        }
    }
}

fn receipt(value: Option<Receipt>) -> String {
    let Some(Receipt { command, outcome }) = value else {
        return "-".into();
    };
    let channel = match command.intent {
        Intent::Move(destination) => destination,
        Intent::Send {
            target: Target::Channel(channel),
            draft,
        } if draft == command.id => channel,
        Intent::Transfer { channel, file } if file == command.id => channel,
        Intent::ChooseSource(generation) => generation.channel.unwrap(),
        _ => panic!("unexpected receipt"),
    };
    let status = match outcome {
        Outcome::MoveDenied(reason) => {
            format!("denied:{}:{}", reason as u16, reason.retry() as u16)
        }
        Outcome::Broadcast(outcome) => format!("broadcast:{}", outcome as u16),
        _ => format!("{outcome:?}").to_ascii_lowercase(),
    };
    format!(
        "{}:{}:{channel}:{status}",
        command.context.epoch, command.id
    )
}

fn encode(client: &Client, error: u16, projection: PermissionProjection) -> String {
    let state = client.snapshot();
    let tree = client
        .tree(state.cursor())
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{}:{}:{}:{}",
                r.id,
                r.parent.map_or(0, Id::get),
                u8::from(r.locked),
                r.visible.map_or("?".into(), |n| n.to_string())
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let fields = project(state.view, state.tree_revision, projection);
    let tree = if tree.is_empty() { "-" } else { &tree };
    let mut encoded = format!(
        "{error}\t{}\t{}\t{}\t{tree}\t{}",
        state.context.epoch,
        state.revision,
        fields[..3].join("\t"),
        fields[3..].join("\t")
    );
    if projection.includes_outcomes() {
        let terminal = client
            .terminal_receipts(state.cursor())
            .unwrap()
            .iter()
            .copied()
            .filter(|result| {
                matches!(projection, PermissionProjection::RecoverableOutcomes)
                    || !matches!(result.outcome, Outcome::Broadcast(_))
            })
            .map(|result| receipt(Some(result)))
            .collect::<Vec<_>>();
        encoded.push('\t');
        if terminal.is_empty() {
            encoded.push('-');
        } else {
            encoded.push_str(&terminal.join(","));
        }
    }
    encoded
}

fn project(v: View, tree_revision: u64, projection: PermissionProjection) -> Vec<String> {
    let share = match v.share {
        Share::Off => "off".into(),
        Share::Choosing(n) => n.to_string(),
        Share::Live => "live".into(),
    };
    let mut fields = vec![
        format!("{:?}", v.phase).to_ascii_lowercase(),
        v.channel.map_or(0, Id::get).to_string(),
        tree_revision.to_string(),
        projection.encode(v.permissions),
        format!(
            "{}{}{}",
            u8::from(v.mic_allowed),
            u8::from(v.microphone_open),
            u8::from(v.deafened)
        ),
        share,
        receipt(v.movement),
        receipt(v.message),
        receipt(v.transfer),
    ];
    if projection.includes_outcomes() {
        fields.push(projection.broadcast_result(v).map_or_else(
            || "-".into(),
            |result| {
                format!(
                    "{}:{}:{}",
                    result.identity.context.epoch, result.identity.request, result.outcome as u16,
                )
            },
        ));
    }
    fields
}

fn replay() -> Vec<String> {
    let mut replay = transition_replay::Replay::new();
    let mut trace = Vec::new();
    for (i, row) in VECTORS.lines().skip(1).enumerate() {
        let f: Vec<_> = row.split('\t').collect();
        assert_eq!(f.len(), 17);
        let n = |j: usize| f[j].parse::<u64>().unwrap();
        let cursor = replay.client.snapshot().cursor();
        let error = if i == 0 {
            assert_eq!(&f[..4], &["7", "ready", "10", "0"]);
            0
        } else {
            replay
                .apply(n(0), f[1], n(2), n(3))
                .err()
                .map_or(0, |e| e as u16)
        };
        let client = &replay.client;
        let state = client.snapshot();
        assert_eq!(state.schema, SCHEMA);
        assert_eq!(state.context.epoch, id(n(5)));
        let actual = encode(client, error, PermissionProjection::Legacy);
        assert_eq!(actual, f[4..].join("\t"), "line {} {}", i + 2, f[1]);
        println!("TS6\t2\t{actual}");
        match client.next_batch(cursor, 1) {
            Batch::Delta { from, to, changes } => {
                assert_eq!(cursor, from);
                assert_eq!(to, state.cursor());
                assert_eq!(changes.len() as u64, to.revision - from.revision);
                if let Some(change) = changes.first() {
                    assert_eq!(change.view, state.view);
                    assert_eq!(change.tree_revision, state.tree_revision);
                }
            }
            Batch::Resync => assert_ne!(cursor.context, state.context),
        }
        trace.push(actual);
    }
    let client = replay.client;
    assert_eq!(client.transport.sent, 4);
    assert_eq!(client.transport.cancellations, 2);
    assert_eq!(client.transport.disconnects, 2);
    assert!(client.transport.queued.is_empty());
    trace
}

#[test]
fn replay_v2() {
    let first = replay();
    assert_eq!(first.len(), 39);
    assert_eq!(first, replay());
}

fn talker() -> (Client, Context) {
    let (mut client, scope) = open();
    input(&mut client, scope, "permissions", 10, 2).unwrap();
    input(&mut client, scope, "allow", 1, 0).unwrap();
    client.submit(scope.command(1, press(&client))).unwrap();
    let capture = client.audio.registration().unwrap();
    assert!(client.audio.capture(capture, 42));
    (client, scope)
}

#[test]
fn privacy_actions_purge_audio_before_return_even_under_backpressure() {
    for intent in [Intent::Mute, Intent::Release, Intent::Deafen(true)] {
        let (mut client, scope) = talker();
        let capture = client.audio.registration().unwrap();
        for i in 1..=16 {
            client
                .transport
                .enqueue(scope.command(i, Intent::Move(id(40))))
                .unwrap();
        }
        assert_eq!(
            client.submit(scope.command(2, Intent::Move(id(50)))),
            Err(Error::Busy)
        );
        assert!(!client.snapshot().view.microphone_open);
        assert!(!client.audio.capture(capture, 43));
        client.submit(scope.command(1, intent)).unwrap();
        assert!(!client.audio.capture(capture, 43));
        assert!(!client.snapshot().view.microphone_open);
        client
            .submit(scope.command(3, Intent::Deafen(false)))
            .unwrap();
        assert!(!client.snapshot().view.microphone_open);
        client.submit(scope.command(4, press(&client))).unwrap();
        let fresh = client.audio.registration().unwrap();
        assert_eq!(client.take_mock_sample(capture), None);
        assert_eq!(client.take_mock_sample(fresh), None);
    }
}

#[test]
fn interruptions_and_permission_changes_never_restore_capture() {
    for update in [
        Update::Interrupted,
        Update::MicPermission(false),
        Update::Placement(id(20)),
        Update::Permissions(id(10), Permissions::default()),
        Update::Lost,
    ] {
        let (mut client, scope) = talker();
        let capture = client.audio.registration().unwrap();
        let wrong_context = AudioCapture {
            context: context(6),
            ..capture
        };
        assert!(!client.audio.capture(wrong_context, 100));
        client.update(scope, 3, update).unwrap();
        assert!(!client.snapshot().view.microphone_open);
        assert!(!client.audio.capture(capture, 101));
        assert_eq!(client.take_mock_sample(capture), None);
    }
    let (mut client, scope) = talker();
    let capture = client.audio.registration().unwrap();
    client.interrupt();
    client.audio.denied = true;
    assert_eq!(
        client.submit(scope.command(2, press(&client))),
        Err(Error::MicDenied)
    );
    assert!(!client.snapshot().view.microphone_open);
    assert!(!client.audio.capture(capture, 102));
}

#[test]
fn reject_stale_consent_and_never_transfer_between_rooms() {
    let (mut client, scope) = talker();
    client
        .submit(scope.command(2, choose_source(&client)))
        .unwrap();
    client
        .submit(scope.command(
            3,
            Intent::Transfer {
                channel: id(10),
                file: id(88),
            },
        ))
        .unwrap();
    client
        .submit(scope.command(4, Intent::Move(id(20))))
        .unwrap();
    assert_eq!(
        client.snapshot().view.transfer.unwrap().outcome,
        Outcome::Aborted
    );
    assert_eq!(
        client.update(scope, 3, Update::BroadcastResult(id(2), true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.snapshot().view.share, Share::Off);
    assert!(!client.snapshot().view.microphone_open);
    client.update(scope, 4, Update::Placement(id(30))).unwrap();
    assert_eq!(
        client.update(scope, 5, Update::Ack(id(4), true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.snapshot().view.channel, Some(id(30)));
    assert_eq!(client.snapshot().view.permissions, Permissions::default());
}

#[test]
fn overflow_resync_recovers_pending_outcome_and_fresh_deltas() {
    let (mut client, scope) = open();
    let paused = client.snapshot().cursor();
    let write = scope.command(
        1,
        Intent::Send {
            target: Target::Peer(id(7)),
            draft: id(2),
        },
    );
    client.submit(write).unwrap();
    let mut cursor = client.snapshot().cursor();
    for n in 1..=10_000 {
        client
            .update(scope, n, Update::MicPermission(n % 2 == 1))
            .unwrap();
        let Batch::Delta { from, to, changes } = client.next_batch(cursor, 1) else {
            panic!("gap at {n}")
        };
        assert_eq!(from, cursor);
        assert_eq!(to.revision, from.revision + 1);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].view.mic_allowed, n % 2 == 1);
        cursor = to;
    }
    assert_eq!(client.history.len(), HISTORY);
    assert!(client.history.capacity() * std::mem::size_of::<Change>() <= 32 * 1024);
    assert_eq!(client.next_batch(paused, 64), Batch::Resync);
    assert_eq!(
        client.snapshot().view.message,
        Some(Receipt {
            command: write,
            outcome: Outcome::Pending
        })
    );
    assert_eq!(
        client.next_batch(
            Cursor {
                revision: cursor.revision + 1,
                ..cursor
            },
            1
        ),
        Batch::Resync
    );
    assert_eq!(
        client.next_batch(
            Cursor {
                schema: 1,
                ..cursor
            },
            1
        ),
        Batch::Resync
    );
    assert_eq!(client.next_batch(cursor, 0), Batch::Resync);
    let first = Cursor {
        revision: cursor.revision - HISTORY as u64,
        ..cursor
    };
    let Batch::Delta { to, changes, .. } = client.next_batch(first, 7) else {
        panic!()
    };
    assert_eq!(changes.len(), 7);
    let Batch::Delta {
        to: last, changes, ..
    } = client.next_batch(to, usize::MAX)
    else {
        panic!()
    };
    assert_eq!(changes.len(), HISTORY - 7);
    assert_eq!(last, cursor);
    client
        .update(scope, 10_001, Update::Ack(id(1), true))
        .unwrap();
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Accepted
    );
    assert_eq!(client.transport.sent, 1);
}

#[test]
fn overflow_recovers_each_broadcast_choice_outcome() {
    let (mut client, scope) = open();
    input(&mut client, scope, "permissions", 10, 2).unwrap();
    let cursor = client.snapshot().cursor();
    let outcomes = [BroadcastOutcome::Canceled, BroadcastOutcome::Failed];
    let receipts = outcomes.map(|outcome| {
        let choice = scope.command(client.last_id + 1, choose_source(&client));
        client.submit(choice).unwrap();
        client
            .update(
                choice.context,
                client.sequence + 1,
                Update::BroadcastCompleted(choice.id, outcome),
            )
            .unwrap();
        Receipt {
            command: choice,
            outcome: Outcome::Broadcast(outcome),
        }
    });
    for _ in 0..HISTORY {
        client.interrupt();
    }
    assert_eq!(client.next_batch(cursor, HISTORY), Batch::Resync);
    let state = client.snapshot();
    assert_eq!(state.view.share, Share::Off);
    assert_eq!(
        state.view.broadcast_result,
        Some(BroadcastReceipt {
            identity: ReceiptId {
                context: scope,
                request: id(2)
            },
            outcome: BroadcastOutcome::Failed,
        })
    );
    assert_eq!(
        client.terminal_receipts(state.cursor()).unwrap(),
        receipts,
        "resync must recover both completed choices in their original context",
    );
}

#[test]
fn overflow_resync_distinguishes_a_failed_broadcast_request_from_stop() {
    let (mut failed, failed_scope) = open();
    let (mut stopped, stopped_scope) = open();
    for (client, scope) in [(&mut failed, failed_scope), (&mut stopped, stopped_scope)] {
        input(client, scope, "permissions", 10, 2).unwrap();
        client
            .submit(scope.command(1, choose_source(client)))
            .unwrap();
    }
    let failed_cursor = failed.snapshot().cursor();
    let stopped_cursor = stopped.snapshot().cursor();
    failed
        .update(failed_scope, 2, Update::BroadcastResult(id(1), false))
        .unwrap();
    stopped
        .submit(stopped_scope.command(2, Intent::StopShare))
        .unwrap();
    for (client, cursor) in [(&mut failed, failed_cursor), (&mut stopped, stopped_cursor)] {
        for _ in 0..HISTORY {
            client.interrupt();
        }
        assert_eq!(client.next_batch(cursor, HISTORY), Batch::Resync);
        assert_eq!(client.snapshot().view.share, Share::Off);
    }
    assert_eq!(
        failed.snapshot().view.broadcast_result,
        Some(BroadcastReceipt {
            identity: ReceiptId {
                context: failed_scope,
                request: id(1),
            },
            outcome: BroadcastOutcome::Unconfirmed,
        })
    );
    assert_eq!(
        stopped.snapshot().view.broadcast_result,
        Some(BroadcastReceipt {
            identity: ReceiptId {
                context: stopped_scope,
                request: id(1),
            },
            outcome: BroadcastOutcome::Interrupted,
        })
    );
}

#[test]
fn invalidation_finishes_pending_choices_and_preserves_completed_ones() {
    for action in [
        "stop",
        "move",
        "placement",
        "revoke",
        "local",
        "event",
        "lost",
        "close",
    ] {
        for completion in [
            None,
            Some(BroadcastOutcome::Started),
            Some(BroadcastOutcome::Canceled),
        ] {
            let (mut client, scope) = open();
            input(&mut client, scope, "permissions", 10, 2).unwrap();
            let choice = scope.command(1, choose_source(&client));
            client.submit(choice).unwrap();
            assert!(client
                .terminal_receipts(client.snapshot().cursor())
                .unwrap()
                .is_empty());
            if let Some(outcome) = completion {
                client
                    .update(scope, 2, Update::BroadcastCompleted(choice.id, outcome))
                    .unwrap();
            }
            match action {
                "stop" => client.submit(scope.command(2, Intent::StopShare)).unwrap(),
                "move" => client
                    .submit(scope.command(2, Intent::Move(id(20))))
                    .unwrap(),
                "placement" => client.update(scope, 3, Update::Placement(id(20))).unwrap(),
                "revoke" => input(&mut client, scope, "permissions", 10, 1).unwrap(),
                "local" => client.interrupt(),
                "event" => client.update(scope, 3, Update::Interrupted).unwrap(),
                "lost" => client.update(scope, 3, Update::Lost).unwrap(),
                "close" => client.close(),
                _ => unreachable!(),
            }
            let before = client.snapshot();
            let outcome = completion.unwrap_or(BroadcastOutcome::Interrupted);
            let receipt = Receipt {
                command: choice,
                outcome: Outcome::Broadcast(outcome),
            };
            assert_eq!(before.view.share, Share::Off, "{action}, {completion:?}");
            assert_eq!(
                before.view.broadcast_result,
                Some(BroadcastReceipt {
                    identity: receipt.identity(),
                    outcome
                })
            );
            assert_eq!(
                client.terminal_receipts(before.cursor()).unwrap(),
                &[receipt]
            );
            let late_error = match action {
                "lost" => Error::NotReady,
                "close" => Error::Closed,
                _ => Error::WrongTarget,
            };
            assert_eq!(
                client.update(scope, 4, Update::BroadcastResult(choice.id, true)),
                Err(late_error)
            );
            assert_eq!(client.snapshot(), before);
            client.interrupt();
            assert_eq!(
                client
                    .terminal_receipts(client.snapshot().cursor())
                    .unwrap(),
                &[receipt]
            );
        }
    }
}

#[test]
fn choices_share_the_receipt_budget_with_writes_and_stops_bypass_it() {
    let (mut client, scope) = open();
    input(&mut client, scope, "permissions", 10, 2).unwrap();
    let send = |n| {
        scope.command(
            n,
            Intent::Send {
                target: Target::Server,
                draft: id(n),
            },
        )
    };
    let full = RECEIPT_CAPACITY as u64;
    for n in 1..full {
        client.submit(send(n)).unwrap();
        input(&mut client, scope, "ack", n, 1).unwrap();
    }
    client.submit(send(full)).unwrap();
    let choice = scope.command(full + 1, choose_source(&client));
    let before = client.snapshot();
    assert_eq!(client.submit(choice), Err(Error::Busy));
    assert_eq!(client.snapshot(), before);
    input(&mut client, scope, "ack", full, 1).unwrap();
    let before = client.snapshot();
    assert_eq!(client.submit(choice), Err(Error::Busy));
    assert_eq!(client.snapshot(), before);
    let receipts = client.terminal_receipts(before.cursor()).unwrap();
    assert_eq!(receipts.len(), RECEIPT_CAPACITY);
    client.acknowledge_receipt(receipts[0].identity()).unwrap();

    client.submit(choice).unwrap();
    assert_eq!(client.transport.sent, full);
    assert!(client.transport.queued.is_empty());
    let before = client.snapshot();
    assert_eq!(client.submit(send(full + 2)), Err(Error::Busy));
    assert_eq!(
        client.acknowledge_receipt(ReceiptId {
            context: scope,
            request: choice.id
        }),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.snapshot(), before);
    client.submit(scope.command(1, Intent::StopShare)).unwrap();
    let receipts = client
        .terminal_receipts(client.snapshot().cursor())
        .unwrap();
    assert_eq!(receipts.len(), RECEIPT_CAPACITY);
    assert_eq!(
        receipts.last(),
        Some(&Receipt {
            command: choice,
            outcome: Outcome::Broadcast(BroadcastOutcome::Interrupted)
        })
    );
    assert_eq!(client.submit(send(full + 2)), Err(Error::Busy));
    client
        .acknowledge_receipt(ReceiptId {
            context: scope,
            request: choice.id,
        })
        .unwrap();
    client.submit(send(full + 2)).unwrap();
}

#[test]
fn previous_control_schemas_are_rejected_without_publishing() {
    let (mut client, scope) = open();
    let before = client.snapshot();
    for schema in 1..SCHEMA {
        assert_eq!(
            client.submit(Command {
                schema,
                ..scope.command(1, Intent::Deafen(true))
            }),
            Err(Error::Schema)
        );
        assert_eq!(
            client.next_batch(
                Cursor {
                    schema,
                    ..before.cursor()
                },
                1
            ),
            Batch::Resync
        );
    }
    assert_eq!(client.snapshot(), before);
}

#[test]
fn scoped_keys_identity_and_reconnect_never_replay_a_write() {
    let (mut client, scope) = open();
    let mut ids = Ids::default();
    let mut key = keys();
    let mut cmd = scope.command(
        ids.issue().unwrap().get(),
        Intent::Send {
            target: Target::Server,
            draft: id(99),
        },
    );
    assert_eq!(ids.issue(), Some(id(2)));
    cmd.schema = 1;
    assert_eq!(client.submit(cmd), Err(Error::Schema));
    cmd.schema = SCHEMA;
    for foreign in [
        Context {
            server: id(61),
            ..scope
        },
        Context {
            identity: id(91),
            ..scope
        },
        context(6),
    ] {
        assert_eq!(
            client.submit(Command {
                context: foreign,
                ..cmd
            }),
            Err(Error::Stale)
        );
        assert_eq!(client.update(foreign, 1, Update::Lost), Err(Error::Stale));
    }
    client.submit(cmd).unwrap();
    client.update(scope, 1, Update::Lost).unwrap();
    key.locked = true;
    assert_eq!(
        client.reconnect(context(8), id(10), &key),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(client.snapshot().view.phase, Phase::Reconnecting);
    key.locked = false;
    assert_eq!(key.unlock(id(60), id(91)), Err(Error::KeyUnavailable));
    assert_eq!(client.reconnect(scope, id(10), &key), Err(Error::Stale));
    client.reconnect(context(9), id(10), &key).unwrap();
    assert_eq!(client.transport.sent, 1);
    assert!(client.transport.queued.is_empty());
    assert_eq!(
        client.snapshot().view.message,
        Some(Receipt {
            command: cmd,
            outcome: Outcome::Uncertain
        })
    );
    assert_eq!(client.submit(cmd), Err(Error::Stale));
    client.close();
    client.close();
    assert_eq!(client.transport.disconnects, 3);
    assert_eq!(
        client.update(client.snapshot().context, 1, Update::Lost),
        Err(Error::Closed)
    );
}

#[derive(Clone, Default)]
struct RecordingDisconnects(Rc<RefCell<Vec<Context>>>);

impl Transport for RecordingDisconnects {
    fn enqueue(&mut self, _: Command) -> Result<(), Error> {
        unreachable!("the admission test submits no commands")
    }

    fn complete(&mut self, _: Context, _: RequestId) {
        unreachable!("the admission test submits no commands")
    }

    fn cancel(&mut self, _: Context, _: RequestId) {
        unreachable!("the admission test submits no commands")
    }

    fn disconnect(&mut self, context: Context) {
        self.0.borrow_mut().push(context);
    }
}

#[test]
fn ready_disconnects_owned_transport_when_key_unlock_fails() {
    let disconnects = RecordingDisconnects::default();
    let locked = MockKey {
        locked: true,
        ..keys()
    };
    let result = Control::ready(
        context(7),
        id(10),
        &locked,
        disconnects.clone(),
        MockAudio::default(),
        FakeClock::default(),
    );
    let rejected = result.err().unwrap();
    assert_eq!(rejected.error, Error::KeyUnavailable);
    assert!(Rc::ptr_eq(&rejected.transport.0, &disconnects.0));
    assert_eq!(disconnects.0.borrow().as_slice(), &[context(7)]);
}

#[test]
fn reconnect_disconnects_only_the_admitted_candidate_when_key_unlock_fails() {
    let disconnects = RecordingDisconnects::default();
    let key = keys();
    let locked = MockKey {
        locked: true,
        ..keys()
    };
    let mut client = Control::ready(
        context(7),
        id(10),
        &key,
        disconnects.clone(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let ready = client.snapshot();
    assert_eq!(
        client.reconnect(context(u64::MAX), id(20), &locked),
        Err(Error::NotReady)
    );
    assert_eq!(client.snapshot(), ready);
    assert!(disconnects.0.borrow().is_empty());

    client.update(ready.context, 1, Update::Lost).unwrap();
    let reconnecting = client.snapshot();
    for inadmissible in [
        context(7),
        Context {
            server: id(61),
            ..context(u64::MAX)
        },
        Context {
            identity: id(91),
            ..context(u64::MAX)
        },
    ] {
        assert_eq!(
            client.reconnect(inadmissible, id(20), &locked),
            Err(Error::Stale)
        );
    }
    assert_eq!(disconnects.0.borrow().as_slice(), &[ready.context]);
    assert_eq!(
        client.reconnect(context(8), id(20), &locked),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(client.snapshot(), reconnecting);
    assert_eq!(
        disconnects.0.borrow().as_slice(),
        &[ready.context, context(8)]
    );

    assert_eq!(
        client.reconnect(context(8), id(20), &key),
        Err(Error::Stale),
        "a failed epoch cannot admit its buffered updates through a retry"
    );
    assert_eq!(client.snapshot(), reconnecting);
    assert_eq!(
        disconnects.0.borrow().as_slice(),
        &[ready.context, context(8)]
    );
    assert_eq!(
        client.update(context(8), 1, Update::Placement(id(30))),
        Err(Error::Stale)
    );
    client.reconnect(context(9), id(20), &key).unwrap();
    let reconnected = client.snapshot();
    assert_eq!(reconnected.context.epoch, id(9));
    assert_eq!(reconnected.revision, reconnecting.revision + 1);
    for rejected in [ready.context, context(8)] {
        assert_eq!(
            client.update(rejected, 1, Update::Placement(id(30))),
            Err(Error::Stale)
        );
    }
    assert_eq!(client.snapshot(), reconnected);
    drop(client);
    assert_eq!(
        disconnects.0.borrow().as_slice(),
        &[ready.context, context(8), reconnected.context]
    );
}

#[test]
fn tree_is_bounded_and_bad_updates_are_atomic() {
    let (mut client, scope) = open();
    let old = client.snapshot().cursor();
    let rows = rooms();
    client.replace_tree(scope, 1, &rows).unwrap();
    let current = client.snapshot();
    assert_eq!(client.tree(old), Err(Error::Stale));
    for (sequence, invalid) in
        (2..).zip([vec![rows[1]], vec![rows[0], rows[0]], vec![rows[0]; 4097]])
    {
        assert_eq!(
            client.replace_tree(scope, sequence, &invalid),
            Err(Error::InvalidTree)
        );
        assert_eq!(
            client.replace_tree(scope, sequence, &rows),
            Err(Error::Duplicate)
        );
        assert_eq!(client.snapshot(), current);
        assert_eq!(client.tree(current.cursor()).unwrap(), &rows);
    }
    let large: Vec<_> = (1..=500)
        .map(|n| Room {
            id: id(n),
            visible: Some(2),
            ..rows[0]
        })
        .collect();
    client.replace_tree(scope, 5, &large).unwrap();
    assert_eq!(client.tree(client.snapshot().cursor()).unwrap(), &large);
}

#[test]
fn pending_channel_text_cannot_follow_a_forced_move() {
    let (mut client, scope) = open();
    client
        .submit(scope.command(
            1,
            Intent::Send {
                target: Target::Channel(id(10)),
                draft: id(7),
            },
        ))
        .unwrap();
    client.update(scope, 1, Update::Placement(id(20))).unwrap();
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Uncertain
    );
    assert!(client.transport.queued.is_empty());
    assert_eq!(
        client.update(scope, 2, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
}

#[test]
fn lost_move_ack_requires_fresh_placement_and_blocks_old_room_commands() {
    let (mut client, scope) = talker();
    client
        .submit(scope.command(2, Intent::Move(id(20))))
        .unwrap();
    client.clock.advance(ACK_TIMEOUT_MS);
    client.tick();
    let v = client.snapshot().view;
    assert_eq!(v.channel, None);
    assert_eq!(v.phase, Phase::Reconnecting);
    assert_eq!(v.movement.unwrap().outcome, Outcome::Uncertain);
    assert_eq!(
        client.submit(scope.command(3, press(&client))),
        Err(Error::NotReady)
    );
    assert!(client.transport.queued.is_empty());
    assert_eq!(client.transport.sent, 1);
    client.reconnect(context(8), id(20), &keys()).unwrap();
    client.tick();
    assert_eq!(client.snapshot().view.channel, Some(id(20)));
    assert!(!client.snapshot().view.microphone_open);
    assert_eq!(client.transport.sent, 1);
}

#[test]
fn acknowledged_commands_free_the_transport_slot() {
    let (mut client, scope) = open();
    for n in 1..=100 {
        let cmd = scope.command(
            n,
            Intent::Send {
                target: Target::Server,
                draft: id(n),
            },
        );
        client.submit(cmd).unwrap();
        client
            .update(scope, n, Update::Ack(id(n), n % 2 == 0))
            .unwrap();
        assert_eq!(client.transport.queued.len(), 0);
        client
            .acknowledge_receipt(ReceiptId {
                context: cmd.context,
                request: cmd.id,
            })
            .unwrap();
    }
    assert_eq!(client.transport.sent, 100);
    assert_eq!(client.transport.cancellations, 0);
}

#[test]
fn an_out_of_order_ack_cannot_confirm_a_future_submission() {
    let (mut client, scope) = open();
    assert_eq!(
        client.update(scope, 1, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
    client
        .submit(scope.command(
            1,
            Intent::Send {
                target: Target::Server,
                draft: id(7),
            },
        ))
        .unwrap();
    assert_eq!(
        client.update(scope, 1, Update::Ack(id(1), true)),
        Err(Error::Duplicate)
    );
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Pending
    );
}

#[test]
fn muted_interruption_publishes_capture_invalidation() {
    let (mut client, scope) = open();
    input(&mut client, scope, "permissions", 10, 2).unwrap();
    input(&mut client, scope, "allow", 1, 0).unwrap();
    let before = client.snapshot();
    client.interrupt();
    let after = client.snapshot();
    assert_eq!(after.revision, before.revision + 1);
    let Batch::Delta { changes, .. } = client.next_batch(before.cursor(), 1) else {
        panic!("muted interruption did not publish a delta");
    };
    assert_eq!(
        changes[0].view.capture_generation,
        after.view.capture_generation
    );
    assert_stale_capture(&mut client, before.view.capture_generation);
    client.submit(scope.command(1, press(&client))).unwrap();
    client
        .submit(scope.command(2, choose_source(&client)))
        .unwrap();
    assert!(client.snapshot().view.microphone_open);
    assert_eq!(client.snapshot().view.share, Share::Choosing(id(2)));
}

fn assert_stale_capture(client: &mut Client, generation: CaptureGeneration) {
    let scope = client.snapshot().context;
    for intent in [Intent::Press(generation), Intent::ChooseSource(generation)] {
        assert_eq!(
            client.submit(scope.command(client.last_id + 1, intent)),
            Err(Error::Stale)
        );
    }
}

#[test]
fn blocked_capture_tokens_expire_when_authorization_recovers() {
    let (mut client, scope) = open();
    input(&mut client, scope, "permissions", 10, 0).unwrap();
    let denied = client.snapshot().view.capture_generation;
    input(&mut client, scope, "permissions", 10, 2).unwrap();
    assert_stale_capture(&mut client, denied);

    let mic_blocked = client.snapshot().view.capture_generation;
    input(&mut client, scope, "allow", 1, 0).unwrap();
    assert_stale_capture(&mut client, mic_blocked);

    client
        .submit(scope.command(1, Intent::Deafen(true)))
        .unwrap();
    let deafened = client.snapshot().view.capture_generation;
    client
        .submit(scope.command(2, Intent::Deafen(false)))
        .unwrap();
    assert_stale_capture(&mut client, deafened);

    let eligible = client.snapshot();
    input(&mut client, scope, "permissions", 10, 2).unwrap();
    input(&mut client, scope, "allow", 1, 0).unwrap();
    client
        .submit(scope.command(3, Intent::Deafen(false)))
        .unwrap();
    assert_eq!(client.snapshot(), eligible);
    client.submit(scope.command(4, press(&client))).unwrap();
    assert!(client.snapshot().view.microphone_open);
}

#[test]
fn source_picker_rotates_capture_through_cancel_and_live() {
    for accepted in [false, true] {
        let (mut client, scope) = talker();
        let off = client.snapshot().view.capture_generation;
        client
            .submit(scope.command(2, choose_source(&client)))
            .unwrap();
        assert_stale_capture(&mut client, off);
        let choosing = client.snapshot().view.capture_generation;
        client
            .update(scope, 3, Update::BroadcastResult(id(2), accepted))
            .unwrap();
        assert_stale_capture(&mut client, choosing);
        if accepted {
            let live = client.snapshot().view.capture_generation;
            client.submit(scope.command(3, Intent::StopShare)).unwrap();
            assert_stale_capture(&mut client, live);
        }
        client
            .submit(scope.command(4, choose_source(&client)))
            .unwrap();
        assert_eq!(client.snapshot().view.share, Share::Choosing(id(4)));
    }
}

#[test]
fn capture_generation_is_bound_to_context_and_placement() {
    let ready = |context: Context, room| {
        let mut client = Client::ready(
            context,
            id(room),
            &MockKey {
                server: context.server,
                identity: context.identity,
                locked: false,
            },
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        let context = client.snapshot().context;
        input(&mut client, context, "permissions", room, 2).unwrap();
        input(&mut client, context, "allow", 1, 0).unwrap();
        client
    };
    let original = context(7);
    let old = ready(original, 10).snapshot();
    for (current, room) in [
        (
            Context {
                server: id(61),
                ..original
            },
            10,
        ),
        (
            Context {
                identity: id(91),
                ..original
            },
            10,
        ),
        (context(8), 10),
        (original, 20),
    ] {
        let mut client = ready(current, room);
        let before = client.snapshot();
        assert_eq!(before.revision, old.revision);
        let results = [
            (1, Intent::Press(old.view.capture_generation)),
            (2, Intent::ChooseSource(old.view.capture_generation)),
        ]
        .map(|(n, intent)| client.submit(before.context.command(n, intent)));
        assert_eq!(results, [Err(Error::Stale); 2], "{current:?} in {room}");
        assert_eq!(client.snapshot(), before);
    }
}

#[test]
fn capability_details_publish_without_invalidating_capture() {
    let (mut client, scope) = open();
    client
        .update(
            scope,
            1,
            Update::Permissions(
                id(10),
                Permissions {
                    talk: AVAILABLE,
                    broadcast: UNSUPPORTED,
                },
            ),
        )
        .unwrap();
    client
        .update(scope, 2, Update::MicPermission(true))
        .unwrap();
    client.submit(scope.command(1, press(&client))).unwrap();
    let registration = client.audio.registration().unwrap();

    let talk = Capability::Available(Evidence::ServerPermissions);
    for (sequence, permissions) in [
        (
            3,
            Permissions {
                talk,
                broadcast: UNSUPPORTED,
            },
        ),
        (
            4,
            Permissions {
                talk,
                broadcast: Capability::Unsupported(
                    UnsupportedReason::IncompatibleCodec,
                    Evidence::Synthetic,
                ),
            },
        ),
    ] {
        let before = client.snapshot();
        client
            .update(scope, sequence, Update::Permissions(id(10), permissions))
            .unwrap();
        let after = client.snapshot();
        assert_eq!(after.revision, before.revision + 1);
        assert_eq!(after.view.permissions, permissions);
        assert_eq!(
            after.view.capture_generation,
            before.view.capture_generation
        );
        assert_eq!(client.audio.registration(), Some(registration));
        assert!(client.can_transmit_audio(registration));
        assert_eq!(
            client.next_batch(before.cursor(), 1),
            Batch::Delta {
                from: before.cursor(),
                to: after.cursor(),
                changes: vec![Change {
                    view: after.view,
                    tree_revision: after.tree_revision
                }],
            }
        );
    }
}

#[test]
fn capture_generation_changes_when_room_or_authorization_changes() {
    for update in [
        Update::Interrupted,
        Update::MicPermission(false),
        Update::Permissions(
            id(10),
            Permissions {
                talk: DENIED,
                broadcast: AVAILABLE,
            },
        ),
        Update::Permissions(
            id(10),
            Permissions {
                talk: AVAILABLE,
                broadcast: DENIED,
            },
        ),
        Update::Placement(id(20)),
    ] {
        let (mut client, scope) = talker();
        let generation = client.snapshot().view.capture_generation;
        client.update(scope, 3, update).unwrap();
        let channel = client.snapshot().view.channel.unwrap().get();
        input(&mut client, scope, "permissions", channel, 2).unwrap();
        input(&mut client, scope, "allow", 1, 0).unwrap();
        assert_stale_capture(&mut client, generation);
    }

    for safety in [
        Intent::Release,
        Intent::Mute,
        Intent::StopShare,
        Intent::Deafen(true),
    ] {
        let (mut client, scope) = talker();
        let generation = client.snapshot().view.capture_generation;
        client.submit(scope.command(1, safety)).unwrap();
        assert_stale_capture(&mut client, generation);
    }

    let (mut client, scope) = talker();
    let generation = client.snapshot().view.capture_generation;
    client.update(scope, 3, Update::Lost).unwrap();
    client.reconnect(context(8), id(10), &keys()).unwrap();
    assert_ne!(client.snapshot().view.capture_generation, generation);
    assert_eq!(
        client.submit(
            client
                .snapshot()
                .context
                .command(1, Intent::Press(generation))
        ),
        Err(Error::Stale)
    );
}

#[test]
fn move_waits_for_both_placement_and_ack() {
    for placement_first in [true, false] {
        let (mut client, scope) = talker();
        client
            .submit(scope.command(2, Intent::Move(id(20))))
            .unwrap();
        let placement = Update::Placement(id(20));
        let ack = Update::Ack(id(2), true);
        let (first, second, expected_channel) = if placement_first {
            (placement, ack, id(20))
        } else {
            (ack, placement, id(10))
        };
        client.update(scope, 3, first).unwrap();
        assert_eq!(client.snapshot().view.channel, Some(expected_channel));
        assert_eq!(
            client.snapshot().view.movement.unwrap().outcome,
            Outcome::Pending
        );
        if placement_first {
            input(&mut client, scope, "permissions", 20, 2).unwrap();
        }
        let blocked = client.snapshot().view.capture_generation;
        client.update(scope, client.sequence + 1, second).unwrap();
        assert_eq!(client.snapshot().view.channel, Some(id(20)));
        assert_eq!(
            client.snapshot().view.movement.unwrap().outcome,
            Outcome::Accepted
        );
        assert_stale_capture(&mut client, blocked);
        input(&mut client, scope, "permissions", 20, 2).unwrap();
        client.submit(scope.command(3, press(&client))).unwrap();
        client
            .submit(scope.command(4, choose_source(&client)))
            .unwrap();
    }
}

#[test]
fn denied_move_invalidates_capture_from_pending_view() {
    let (mut client, scope) = talker();
    client
        .submit(scope.command(2, Intent::Move(id(20))))
        .unwrap();
    let blocked = client.snapshot().view.capture_generation;
    client.update(scope, 3, Update::Ack(id(2), false)).unwrap();
    assert_eq!(
        client.snapshot().view.movement.unwrap().outcome,
        Outcome::Denied
    );
    assert_stale_capture(&mut client, blocked);
    client.submit(scope.command(3, press(&client))).unwrap();
    client
        .submit(scope.command(4, choose_source(&client)))
        .unwrap();
}

#[test]
fn ordered_input_cannot_pass_an_expired_move_before_tick() {
    let permissions = Update::Permissions(
        id(20),
        Permissions {
            talk: AVAILABLE,
            broadcast: AVAILABLE,
        },
    );
    for update in [Some(permissions), Some(Update::MicPermission(true)), None] {
        let run = |tick_first| {
            let (mut client, scope) = open();
            client
                .submit(scope.command(1, Intent::Move(id(20))))
                .unwrap();
            client.update(scope, 1, Update::Placement(id(20))).unwrap();
            client.clock.advance(ACK_TIMEOUT_MS);
            let before = client.snapshot();
            assert_eq!(client.update(context(6), 2, permissions), Err(Error::Stale));
            assert_eq!(client.update(scope, 1, permissions), Err(Error::Duplicate));
            assert_eq!(client.snapshot(), before);
            if tick_first {
                client.tick();
            }
            let result = match update {
                Some(update) => client.update(scope, 2, update),
                None => client.replace_tree(scope, 2, &rooms()),
            };
            let after = client.snapshot();
            assert_eq!(
                result,
                Err(Error::NotReady),
                "{update:?}, tick first {tick_first}"
            );
            assert_eq!(after.view.phase, Phase::Reconnecting);
            assert_eq!(after.view.channel, None);
            assert_eq!(after.view.movement.unwrap().outcome, Outcome::Uncertain);
            assert!(client.tree(after.cursor()).unwrap().is_empty());
            assert_eq!(client.terminal_receipts(after.cursor()).unwrap().len(), 1);
            assert_eq!(after.view.capture_generation.context, scope);
            assert_eq!(after.view.movement.unwrap().command.context, scope);
            encode(&client, 0, PermissionProjection::RecoverableOutcomes)
        };
        assert_eq!(run(false), run(true));
    }
}

#[test]
fn move_contradictions_or_one_sided_deadlines_require_resync() {
    for first in [Update::Placement(id(20)), Update::Ack(id(1), true)] {
        for denied in [true, false] {
            let (mut client, scope) = open();
            client
                .submit(scope.command(1, Intent::Move(id(20))))
                .unwrap();
            client.update(scope, 1, first).unwrap();
            if denied {
                client.update(scope, 2, Update::Ack(id(1), false)).unwrap();
            } else {
                client.advance(ACK_TIMEOUT_MS - 1);
                assert_eq!(
                    client.snapshot().view.movement.unwrap().outcome,
                    Outcome::Pending
                );
                client.advance(1);
            }
            let view = client.snapshot().view;
            assert_eq!(view.phase, Phase::Reconnecting);
            assert_eq!(view.channel, None);
            assert_eq!(view.movement.unwrap().outcome, Outcome::Uncertain);
            assert!(client.transport.queued.is_empty());
            assert_eq!(client.transport.sent, 1);
        }
    }
}

#[test]
fn paired_move_result_with_conflicting_placement_requires_resync() {
    let (mut client, scope) = open();
    client
        .submit(scope.command(1, Intent::Move(id(20))))
        .unwrap();
    client
        .update(scope, 1, Update::MoveConfirmed(id(1), id(30)))
        .unwrap();
    let view = client.snapshot().view;
    assert_eq!(view.phase, Phase::Reconnecting);
    assert_eq!(view.movement.unwrap().outcome, Outcome::Uncertain);
    assert!(client.transport.queued.is_empty());
}

#[test]
fn late_move_confirmation_applies_placement_without_reopening_its_receipt() {
    let (mut client, scope) = open();
    client
        .submit(scope.command(1, Intent::Move(id(20))))
        .unwrap();
    client.update(scope, 1, Update::Placement(id(30))).unwrap();
    client
        .update(
            scope,
            2,
            Update::Permissions(
                id(30),
                Permissions {
                    talk: AVAILABLE,
                    broadcast: AVAILABLE,
                },
            ),
        )
        .unwrap();
    client
        .update(scope, 3, Update::MicPermission(true))
        .unwrap();
    client.submit(scope.command(2, press(&client))).unwrap();
    let choice = scope.command(3, choose_source(&client));
    client.submit(choice).unwrap();
    client
        .update(scope, 4, Update::BroadcastResult(id(3), true))
        .unwrap();
    let send = Intent::Send {
        target: Target::Channel(id(30)),
        draft: id(99),
    };
    client.submit(scope.command(4, send)).unwrap();
    let capture = client.audio.registration().unwrap();
    assert!(client.audio.capture(capture, 42));
    let before = client.snapshot();
    let movement = before.view.movement.unwrap();
    assert_eq!(movement.outcome, Outcome::Uncertain);
    let confirmation = Update::MoveConfirmed(id(1), id(20));
    assert_eq!(
        client.update(context(6), 5, confirmation),
        Err(Error::Stale)
    );
    assert_eq!(client.update(scope, 4, confirmation), Err(Error::Duplicate));
    assert_eq!(
        client.update(scope, 5, Update::MoveConfirmed(id(1), id(30))),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.snapshot(), before);
    assert_eq!(client.take_mock_sample(capture), Some(42));
    assert!(client.audio.capture(capture, 43));

    assert_eq!(
        client.update(scope, 6, confirmation),
        Err(Error::WrongTarget)
    );
    let after = client.snapshot();
    assert_eq!(after.view.channel, Some(id(20)));
    assert_eq!(after.view.permissions, Permissions::default());
    assert_eq!(after.view.share, Share::Off);
    assert!(!after.view.microphone_open);
    assert_ne!(
        after.view.capture_generation,
        before.view.capture_generation
    );
    assert!(!client.can_transmit_audio(capture));
    assert_eq!(client.audio.take(capture), None);
    assert!(!client.audio.capture(capture, 44));
    assert_eq!(after.view.movement, Some(movement));
    let message = after.view.message.unwrap();
    assert_eq!(message.outcome, Outcome::Uncertain);
    assert_eq!(
        client.terminal_receipts(after.cursor()).unwrap(),
        &[
            movement,
            Receipt {
                command: choice,
                outcome: Outcome::Broadcast(BroadcastOutcome::Started)
            },
            message
        ]
    );
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(
        client.next_batch(before.cursor(), 1),
        Batch::Delta {
            from: before.cursor(),
            to: after.cursor(),
            changes: vec![Change {
                view: after.view,
                tree_revision: after.tree_revision,
            }],
        }
    );
    assert!(client.transport.queued.is_empty());
    assert_eq!(
        client.submit(scope.command(5, send)),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.transport.sent, 2);
}

#[test]
fn late_move_confirmation_reconciles_a_different_pending_move_by_placement() {
    for target in [id(20), id(40)] {
        let (mut client, scope) = open();
        client
            .submit(scope.command(1, Intent::Move(id(20))))
            .unwrap();
        client.update(scope, 1, Update::Placement(id(30))).unwrap();
        let next = scope.command(2, Intent::Move(target));
        client.submit(next).unwrap();
        assert_eq!(
            client.update(scope, 2, Update::MoveConfirmed(id(1), id(20))),
            Err(Error::WrongTarget)
        );
        assert_eq!(client.snapshot().view.channel, Some(id(20)));
        let outcome = if target == id(20) {
            assert_eq!(
                client.snapshot().view.movement.unwrap().outcome,
                Outcome::Pending
            );
            assert_eq!(client.transport.queued.front(), Some(&next));
            client.update(scope, 3, Update::Ack(id(2), true)).unwrap();
            Outcome::Accepted
        } else {
            Outcome::Uncertain
        };
        assert_eq!(
            client.snapshot().view.movement,
            Some(Receipt {
                command: next,
                outcome
            })
        );
        assert!(client.transport.queued.is_empty());
    }
}

#[test]
fn transfer_times_out_alongside_send_without_retry() {
    let (mut client, scope) = open();
    client
        .submit(scope.command(
            1,
            Intent::Send {
                target: Target::Server,
                draft: id(1),
            },
        ))
        .unwrap();
    client
        .submit(scope.command(
            2,
            Intent::Transfer {
                channel: id(10),
                file: id(2),
            },
        ))
        .unwrap();
    client.advance(ACK_TIMEOUT_MS);
    let view = client.snapshot().view;
    assert_eq!(view.message.unwrap().outcome, Outcome::Uncertain);
    assert_eq!(view.transfer.unwrap().outcome, Outcome::Uncertain);
    assert!(client.transport.queued.is_empty());
    assert_eq!(client.transport.sent, 2);
    assert_eq!(
        client.update(scope, 1, Update::Ack(id(2), true)),
        Err(Error::WrongTarget)
    );
}

#[test]
fn delayed_drain_preserves_independent_deadline_order_across_boundaries() {
    for stagger in [0, 250] {
        let run = |step_deadlines, finish| {
            let (mut client, scope) = open();
            client
                .submit(scope.command(
                    1,
                    Intent::Transfer {
                        channel: id(10),
                        file: id(1),
                    },
                ))
                .unwrap();
            client.clock.advance(stagger);
            client
                .submit(scope.command(
                    2,
                    Intent::Send {
                        target: Target::Server,
                        draft: id(2),
                    },
                ))
                .unwrap();
            client.clock.advance(ACK_TIMEOUT_MS - stagger);
            if step_deadlines && stagger != 0 {
                client.tick();
                let view = client.snapshot().view;
                assert_eq!(view.transfer.unwrap().outcome, Outcome::Uncertain);
                assert_eq!(view.message.unwrap().outcome, Outcome::Pending);
            }
            client.clock.advance(stagger);
            match finish {
                0 => client.tick(),
                1 => client.update(scope, 1, Update::Lost).unwrap(),
                2 => client.close(),
                _ => unreachable!(),
            }
            assert!(client.transport.queued.is_empty());
            assert_eq!(client.transport.cancellations, 2);
            client
                .terminal_receipts(client.snapshot().cursor())
                .unwrap()
                .iter()
                .map(|receipt| (receipt.command.id, receipt.outcome))
                .collect::<Vec<_>>()
        };
        let ids = if stagger == 0 { [2, 1] } else { [1, 2] };
        let expected = ids.map(|n| (id(n), Outcome::Uncertain));
        for finish in 0..=2 {
            assert_eq!(run(true, finish), expected);
            assert_eq!(run(false, finish), expected);
        }
    }
}

#[derive(Clone, Default)]
struct ObservedAudio(Rc<RefCell<MockAudio>>);

impl AudioSource for ObservedAudio {
    fn start(&mut self, capture: AudioCapture) -> Result<(), Error> {
        self.0.borrow_mut().start(capture)
    }

    fn stop_and_purge(&mut self) {
        self.0.borrow_mut().stop_and_purge();
    }
}

struct ObservingTransport {
    audio: ObservedAudio,
    capture: Option<AudioCapture>,
    observed: Vec<(&'static str, Option<i16>, bool)>,
    inner: MockTransport,
    reject_move: bool,
}

impl ObservingTransport {
    fn observe(&mut self, action: &'static str) {
        let capture = self.capture.unwrap();
        let mut audio = self.audio.0.borrow_mut();
        self.observed
            .push((action, audio.take(capture), audio.capture(capture, 43)));
    }
}

impl Transport for ObservingTransport {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        if matches!(command.intent, Intent::Move(_)) {
            self.observe("move enqueue");
            if self.reject_move {
                return Err(Error::Busy);
            }
        }
        self.inner.enqueue(command)
    }

    fn complete(&mut self, context: Context, id: RequestId) {
        self.inner.complete(context, id);
    }

    fn cancel(&mut self, context: Context, id: RequestId) {
        self.observe("cancel");
        self.inner.cancel(context, id);
    }

    fn disconnect(&mut self, context: Context) {
        self.observe("disconnect");
        self.inner.disconnect(context);
    }
}

#[test]
fn movement_and_disconnect_purge_capture_before_transport_calls() {
    #[derive(Clone, Copy, Debug)]
    enum Boundary {
        Move,
        BusyMove,
        Placement,
        LateMoveConfirmation,
        Lost,
        Close,
    }

    let context = context(7);
    for boundary in [
        Boundary::Move,
        Boundary::BusyMove,
        Boundary::Placement,
        Boundary::LateMoveConfirmation,
        Boundary::Lost,
        Boundary::Close,
    ] {
        for expired in [false, true] {
            let audio = ObservedAudio::default();
            let transport = ObservingTransport {
                audio: audio.clone(),
                capture: None,
                observed: Vec::new(),
                inner: MockTransport::default(),
                reject_move: matches!(boundary, Boundary::BusyMove),
            };
            let mut client = Control::ready(
                context,
                id(10),
                &keys(),
                transport,
                audio.clone(),
                FakeClock::default(),
            )
            .unwrap();
            let context = client.snapshot().context;
            client
                .update(
                    context,
                    1,
                    Update::Permissions(
                        id(10),
                        Permissions {
                            talk: AVAILABLE,
                            broadcast: AVAILABLE,
                        },
                    ),
                )
                .unwrap();
            client
                .update(context, 2, Update::MicPermission(true))
                .unwrap();
            let token = client.snapshot().view.capture_generation;
            client
                .submit(context.command(1, Intent::Press(token)))
                .unwrap();
            let capture = audio.0.borrow().registration().unwrap();
            client.transport.capture = Some(capture);
            assert!(audio.0.borrow_mut().capture(capture, 42));
            client
                .submit(context.command(
                    2,
                    Intent::Transfer {
                        channel: id(10),
                        file: id(2),
                    },
                ))
                .unwrap();
            if expired {
                client.clock.advance(ACK_TIMEOUT_MS);
            }
            let expected: &[&str] = match boundary {
                Boundary::Move => {
                    client
                        .submit(context.command(3, Intent::Move(id(20))))
                        .unwrap();
                    if expired {
                        &["cancel", "move enqueue"]
                    } else {
                        &["move enqueue", "cancel"]
                    }
                }
                Boundary::BusyMove => {
                    assert_eq!(
                        client.submit(context.command(3, Intent::Move(id(20)))),
                        Err(Error::Busy)
                    );
                    assert_eq!(client.snapshot().view.movement, None);
                    assert_eq!(
                        client.submit(context.command(3, Intent::Press(token))),
                        Err(Error::Stale)
                    );
                    if expired {
                        &["cancel", "move enqueue"]
                    } else {
                        &["move enqueue"]
                    }
                }
                Boundary::Placement => {
                    client
                        .update(context, 3, Update::Placement(id(20)))
                        .unwrap();
                    &["cancel"]
                }
                Boundary::LateMoveConfirmation => {
                    assert_eq!(
                        client.update(context, 3, Update::MoveConfirmed(id(99), id(20))),
                        Err(Error::WrongTarget)
                    );
                    &["cancel"]
                }
                Boundary::Lost => {
                    client.update(context, 3, Update::Lost).unwrap();
                    &["cancel", "disconnect"]
                }
                Boundary::Close => {
                    client.close();
                    &["cancel", "disconnect"]
                }
            };
            let expected: Vec<_> = expected
                .iter()
                .map(|action| (*action, None, false))
                .collect();
            assert_eq!(
                client.transport.observed, expected,
                "{boundary:?}, expired {expired}"
            );
            assert!(!client.snapshot().view.microphone_open);
            assert!(!audio.0.borrow_mut().capture(capture, 44));
        }
    }
}

#[test]
fn late_transfer_ack_cannot_confirm_before_periodic_tick() {
    let (mut client, scope) = open();
    client
        .submit(scope.command(
            1,
            Intent::Transfer {
                channel: id(10),
                file: id(1),
            },
        ))
        .unwrap();
    client.clock.advance(ACK_TIMEOUT_MS);
    assert_eq!(
        client.update(scope, 1, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(
        client.snapshot().view.transfer.unwrap().outcome,
        Outcome::Uncertain
    );
    assert!(client.transport.queued.is_empty());
}

#[test]
fn elapsed_transfer_deadline_takes_priority_over_cancellation() {
    #[derive(Clone, Copy, Debug)]
    enum Cancel {
        Abort,
        Lost,
        Close,
        Move,
        Placement,
    }

    for action in [
        Cancel::Abort,
        Cancel::Lost,
        Cancel::Close,
        Cancel::Move,
        Cancel::Placement,
    ] {
        let run = |elapsed, tick_first| {
            let (mut client, scope) = talker();
            let capture = client.audio.registration().unwrap();
            client
                .submit(scope.command(
                    2,
                    Intent::Send {
                        target: Target::Server,
                        draft: id(1),
                    },
                ))
                .unwrap();
            client
                .submit(scope.command(
                    3,
                    Intent::Transfer {
                        channel: id(10),
                        file: id(2),
                    },
                ))
                .unwrap();
            client.clock.advance(elapsed);
            if tick_first {
                client.tick();
            }
            let result = match action {
                Cancel::Abort => client.submit(scope.command(4, Intent::Abort(id(3)))),
                Cancel::Lost => client.update(scope, 3, Update::Lost),
                Cancel::Close => {
                    client.close();
                    Ok(())
                }
                Cancel::Move => client.submit(scope.command(4, Intent::Move(id(20)))),
                Cancel::Placement => client.update(scope, 3, Update::Placement(id(20))),
            };
            (result, client, capture)
        };

        let (result, early, _) = run(ACK_TIMEOUT_MS - 1, false);
        assert_eq!(result, Ok(()));
        assert_eq!(
            early.snapshot().view.transfer.unwrap().outcome,
            Outcome::Aborted,
            "{action:?}"
        );

        let (result, mut at_deadline, capture) = run(ACK_TIMEOUT_MS, false);
        assert_eq!(
            at_deadline.take_mock_sample(capture),
            matches!(action, Cancel::Abort).then_some(42)
        );

        let (expected, tick_first, _) = run(ACK_TIMEOUT_MS, true);
        assert_eq!(result, expected, "{action:?}");
        for client in [&at_deadline, &tick_first] {
            let state = client.snapshot();
            let message = state.view.message.unwrap();
            let transfer = state.view.transfer.unwrap();
            assert_eq!(message.command.context, state.context);
            assert_eq!(transfer.command.context, state.context);
            assert_eq!(message.outcome, Outcome::Uncertain, "{action:?}");
            assert_eq!(transfer.outcome, Outcome::Uncertain, "{action:?}");
            assert_eq!(
                client.terminal_receipts(state.cursor()).unwrap(),
                &[message, transfer]
            );
            let expected = matches!(action, Cancel::Move)
                .then(|| state.context.command(4, Intent::Move(id(20))));
            assert!(
                client.transport.queued.iter().copied().eq(expected),
                "{action:?}"
            );
            assert_eq!(client.transport.cancellations, 2, "{action:?}");
        }
    }
}

#[test]
fn transfer_cancellation_clears_its_own_deadline_and_slot() {
    let (mut client, scope) = open();
    let transfer = |n| {
        scope.command(
            n,
            Intent::Transfer {
                channel: id(10),
                file: id(n),
            },
        )
    };
    client.submit(transfer(1)).unwrap();
    client.advance(ACK_TIMEOUT_MS / 2);
    client
        .submit(scope.command(2, Intent::Abort(id(1))))
        .unwrap();
    client
        .submit(scope.command(
            3,
            Intent::Send {
                target: Target::Server,
                draft: id(3),
            },
        ))
        .unwrap();
    client.submit(transfer(4)).unwrap();
    client.advance(ACK_TIMEOUT_MS / 2);
    let view = client.snapshot().view;
    assert_eq!(view.message.unwrap().outcome, Outcome::Pending);
    assert_eq!(view.transfer.unwrap().outcome, Outcome::Pending);
    assert_eq!(
        client.update(scope, 1, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
    client.update(scope, 2, Update::Ack(id(3), true)).unwrap();
    client.advance(ACK_TIMEOUT_MS / 2);
    let view = client.snapshot().view;
    assert_eq!(view.message.unwrap().outcome, Outcome::Accepted);
    assert_eq!(view.transfer.unwrap().outcome, Outcome::Uncertain);
    assert!(client.transport.queued.is_empty());
    assert_eq!(client.transport.sent, 3);
    assert_eq!(client.transport.cancellations, 2);
}

#[test]
fn lost_link_aborts_local_transfer_and_keeps_late_server_completion_unconfirmed() {
    let (mut client, scope) = open();
    let transfer = scope.command(
        1,
        Intent::Transfer {
            channel: id(10),
            file: id(2),
        },
    );
    client.submit(transfer).unwrap();
    client.update(scope, 1, Update::Lost).unwrap();
    let aborted = Receipt {
        command: transfer,
        outcome: Outcome::Aborted,
    };
    assert_eq!(client.snapshot().view.transfer, Some(aborted));
    assert!(client.transport.queued.is_empty());
    assert_eq!(client.transport.cancellations, 1);
    assert_eq!(
        client.update(scope, 2, Update::Ack(id(1), true)),
        Err(Error::NotReady)
    );

    client.reconnect(context(8), id(10), &keys()).unwrap();
    let reconnected = client.snapshot();
    assert_eq!(
        client.update(scope, 2, Update::Ack(id(1), true)),
        Err(Error::Stale)
    );
    assert_eq!(client.snapshot(), reconnected);
    assert_eq!(
        client.terminal_receipts(reconnected.cursor()).unwrap(),
        &[aborted]
    );
    assert!(client.transport.queued.is_empty());
    assert_eq!(client.transport.sent, 1);
}

#[test]
fn terminal_receipts_survive_replacement_and_history_overflow() {
    let (mut client, scope) = open();
    let send = |n| {
        scope.command(
            n,
            Intent::Send {
                target: Target::Server,
                draft: id(n),
            },
        )
    };
    let paused = client.snapshot().cursor();
    client.submit(send(1)).unwrap();
    client.update(scope, 1, Update::Ack(id(1), false)).unwrap();
    client.submit(send(2)).unwrap();
    client.update(scope, 2, Update::Ack(id(2), true)).unwrap();
    for n in 3..=HISTORY as u64 + 3 {
        client
            .update(scope, n, Update::MicPermission(n % 2 == 1))
            .unwrap();
    }
    assert_eq!(client.next_batch(paused, HISTORY), Batch::Resync);
    assert_eq!(client.terminal_receipts(paused), Err(Error::Stale));
    assert_eq!(
        client
            .terminal_receipts(client.snapshot().cursor())
            .unwrap(),
        &[
            Receipt {
                command: send(1),
                outcome: Outcome::Denied,
            },
            Receipt {
                command: send(2),
                outcome: Outcome::Accepted,
            },
        ]
    );
}

#[test]
fn receipt_backpressure_reserves_pending_space_without_blocking_privacy() {
    let (mut client, scope) = talker();
    let capture = client.audio.registration().unwrap();
    let send = |n| {
        scope.command(
            n,
            Intent::Send {
                target: Target::Server,
                draft: id(n),
            },
        )
    };
    for n in 2..=RECEIPT_CAPACITY as u64 {
        client.submit(send(n)).unwrap();
        input(&mut client, scope, "ack", n, 0).unwrap();
    }
    let blocked = RECEIPT_CAPACITY as u64 + 2;
    let transfer = scope.command(
        blocked - 1,
        Intent::Transfer {
            channel: id(10),
            file: id(100),
        },
    );
    client.submit(transfer).unwrap();
    let before = client.snapshot();
    assert_eq!(client.submit(send(blocked)), Err(Error::Busy));
    assert_eq!(client.snapshot(), before);
    assert_eq!(
        client.terminal_receipts(before.cursor()).unwrap().len(),
        RECEIPT_CAPACITY - 1
    );
    client.submit(scope.command(1, Intent::Mute)).unwrap();
    assert!(!client.audio.capture(capture, 44));
    assert_eq!(client.take_mock_sample(capture), None);
    client
        .submit(scope.command(blocked, Intent::Abort(transfer.id)))
        .unwrap();
    assert_eq!(client.submit(send(blocked + 1)), Err(Error::Busy));
    let current = client.snapshot().cursor();
    let terminal = client.terminal_receipts(current).unwrap();
    assert_eq!(terminal.len(), RECEIPT_CAPACITY);
    assert_eq!(terminal.last().unwrap().outcome, Outcome::Aborted);
    let first = terminal[0].identity();
    client.acknowledge_receipt(first).unwrap();
    assert_eq!(client.terminal_receipts(current), Err(Error::Stale));
    assert_eq!(client.acknowledge_receipt(first), Err(Error::WrongTarget));
    client.submit(send(blocked + 1)).unwrap();
}

#[test]
fn acknowledging_an_old_receipt_preserves_reused_request_id() {
    let (mut client, scope) = open();
    let old = scope.command(
        1,
        Intent::Send {
            target: Target::Server,
            draft: id(1),
        },
    );
    client.submit(old).unwrap();
    client.update(scope, 1, Update::Lost).unwrap();
    let old_cursor = client.snapshot().cursor();
    client.reconnect(context(8), id(10), &keys()).unwrap();
    let new = Command {
        context: client.snapshot().context,
        ..old
    };
    client.submit(new).unwrap();
    client
        .update(new.context, 1, Update::Ack(new.id, true))
        .unwrap();
    assert_eq!(client.terminal_receipts(old_cursor), Err(Error::Stale));
    let current = client.snapshot().cursor();
    let terminal = client.terminal_receipts(current).unwrap();
    assert_eq!(terminal.len(), 2);
    assert_eq!(terminal[0].command, old);
    assert_eq!(terminal[1].command, new);
    let old_identity = terminal[0].identity();
    let new_outcome = terminal[1];
    client.acknowledge_receipt(old_identity).unwrap();
    let current = client.snapshot().cursor();
    assert_eq!(client.terminal_receipts(current).unwrap(), &[new_outcome]);
}

#[test]
fn old_callback_cannot_enqueue_after_fresh_ptt_in_the_same_context() {
    let (mut client, scope) = talker();
    let delayed_callback = client.audio.registration().unwrap();
    client.interrupt();
    client.submit(scope.command(2, press(&client))).unwrap();
    assert!(client.snapshot().view.microphone_open);
    assert!(
        !client.audio.capture(delayed_callback, 99),
        "stale callback queued audio after a fresh PTT"
    );
    assert_eq!(client.take_mock_sample(delayed_callback), None);
    let fresh = client.audio.registration().unwrap();
    assert_ne!(fresh, delayed_callback);
    assert_eq!(client.take_mock_sample(fresh), None);
    assert!(client.audio.capture(fresh, 43));
    assert_eq!(client.take_mock_sample(delayed_callback), None);
    assert_eq!(client.take_mock_sample(fresh), Some(43));
}

#[test]
fn partial_audio_start_is_purged_and_requires_fresh_activation() {
    #[derive(Default)]
    struct PartialAudio {
        source: MockAudio,
        failed: Option<AudioCapture>,
    }

    impl AudioSource for PartialAudio {
        fn start(&mut self, capture: AudioCapture) -> Result<(), Error> {
            self.source.start(capture)?;
            if self.failed.is_none() {
                self.failed = Some(capture);
                assert!(self.source.capture(capture, 99));
                return Err(Error::MicDenied);
            }
            Ok(())
        }

        fn stop_and_purge(&mut self) {
            self.source.stop_and_purge();
        }
    }

    let context = context(7);
    let mut client = Control::ready(
        context,
        id(10),
        &keys(),
        MockTransport::default(),
        PartialAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let context = client.snapshot().context;
    client
        .update(
            context,
            1,
            Update::Permissions(
                id(10),
                Permissions {
                    talk: AVAILABLE,
                    broadcast: UNSUPPORTED,
                },
            ),
        )
        .unwrap();
    client
        .update(context, 2, Update::MicPermission(true))
        .unwrap();
    let before = client.snapshot();
    let token = before.view.capture_generation;
    assert_eq!(
        client.submit(context.command(1, Intent::Press(token))),
        Err(Error::MicDenied)
    );
    let after = client.snapshot();
    assert!(!after.view.microphone_open);
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(
        client.next_batch(before.cursor(), 1),
        Batch::Delta {
            from: before.cursor(),
            to: after.cursor(),
            changes: vec![Change {
                view: after.view,
                tree_revision: after.tree_revision
            }],
        }
    );
    let failed = client.audio.failed.unwrap();
    assert_eq!(
        client.audio.source.take(failed),
        None,
        "start error leaked a queued sample"
    );
    assert!(!client.can_transmit_audio(failed));
    assert!(!client.audio.source.capture(failed, 99));
    assert_eq!(
        client.submit(context.command(2, Intent::Press(token))),
        Err(Error::Stale)
    );
    assert_eq!(client.snapshot(), after);
    let fresh_intent = Intent::Press(client.snapshot().view.capture_generation);
    client.submit(context.command(2, fresh_intent)).unwrap();
    let fresh = client.audio.source.registration().unwrap();
    assert_ne!(fresh, failed);
    assert!(!client.audio.source.capture(failed, 99));
    assert!(!client.can_transmit_audio(failed));
    assert!(client.can_transmit_audio(fresh));
    assert_eq!(client.audio.source.take(fresh), None);
}

#[test]
fn ordered_tree_and_permission_inputs_publish_all_due_writes_first() {
    for tree in [true, false] {
        let (mut client, scope) = open();
        input(&mut client, scope, "tree", 0, 0).unwrap();
        input(&mut client, scope, "transfer", 1, 10).unwrap();
        client.clock.advance(200);
        input(&mut client, scope, "send", 2, 10).unwrap();
        client.clock.advance(ACK_TIMEOUT_MS);
        let before = client.snapshot().cursor();
        assert_eq!(client.replace_tree(context(6), 2, &[]), Err(Error::Stale));
        assert_eq!(client.replace_tree(scope, 1, &[]), Err(Error::Duplicate));
        assert_eq!(client.snapshot().cursor(), before);
        if tree {
            client.replace_tree(scope, 2, &[]).unwrap();
        } else {
            input(&mut client, scope, "permissions", 10, 2).unwrap();
        }
        let after = client.snapshot();
        assert_eq!(
            after.view.transfer.unwrap().outcome,
            Outcome::Uncertain,
            "ordered input left an expired transfer pending"
        );
        assert_eq!(after.view.message.unwrap().outcome, Outcome::Uncertain);
        let Batch::Delta { from, to, changes } = client.next_batch(before, 3) else {
            panic!("missing contiguous deltas");
        };
        assert_eq!(from, before);
        assert_eq!(to, after.cursor());
        assert_eq!(changes.len(), 3);
        assert_eq!(
            changes[0].view.transfer.unwrap().outcome,
            Outcome::Uncertain
        );
        assert_eq!(changes[0].view.message.unwrap().outcome, Outcome::Pending);
        assert_eq!(
            changes[1].view.transfer.unwrap().outcome,
            Outcome::Uncertain
        );
        assert_eq!(changes[1].view.message.unwrap().outcome, Outcome::Uncertain);
        assert_eq!(changes[0].tree_revision, 1);
        assert_eq!(changes[1].tree_revision, 1);
        assert_eq!(changes[0].view.permissions, Permissions::default());
        assert_eq!(changes[1].view.permissions, Permissions::default());
        assert_eq!(changes[2].view, after.view);
        assert_eq!(changes[2].tree_revision, after.tree_revision);
        assert!(client.transport.queued.is_empty());
    }
}

#[test]
fn move_expiry_preserves_the_order_of_due_server_writes() {
    for message_first in [true, false] {
        let (mut client, scope) = open();
        let send = Intent::Send {
            target: Target::Server,
            draft: id(1),
        };
        let movement = Intent::Move(id(20));
        let intents = if message_first {
            [send, movement]
        } else {
            [movement, send]
        };
        client.submit(scope.command(1, intents[0])).unwrap();
        client.clock.advance(250);
        client.submit(scope.command(2, intents[1])).unwrap();
        client.clock.advance(ACK_TIMEOUT_MS);
        let before = client.snapshot().cursor();
        assert_eq!(
            client.replace_tree(scope, 1, &rooms()),
            Err(Error::NotReady)
        );
        let after = client.snapshot();
        let Batch::Delta { from, to, changes } = client.next_batch(before, 2) else {
            panic!("move expiry must be visible in the current epoch");
        };
        assert_eq!(from, before);
        assert_eq!(to, after.cursor());
        assert_eq!(
            to.revision,
            from.revision + if message_first { 2 } else { 1 }
        );
        if message_first {
            assert_eq!(changes[0].view.phase, Phase::Ready);
            assert_eq!(changes[0].view.movement.unwrap().outcome, Outcome::Pending);
            assert_eq!(changes[0].view.message.unwrap().outcome, Outcome::Uncertain);
        }
        assert_eq!(changes.last().unwrap().view, after.view);
        assert_eq!(after.view.phase, Phase::Reconnecting);
        assert_eq!(after.view.movement.unwrap().outcome, Outcome::Uncertain);
        assert_eq!(after.view.message.unwrap().outcome, Outcome::Uncertain);
        let terminal = client.terminal_receipts(after.cursor()).unwrap();
        assert_eq!(terminal.len(), 2);
        assert_eq!(terminal[0].command.id, id(1));
        assert_eq!(terminal[1].command.id, id(2));
        assert!(client.transport.queued.is_empty());
    }
}
