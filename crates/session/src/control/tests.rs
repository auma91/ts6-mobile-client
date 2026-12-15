use super::*;
use crate::ports::mock::*;

const VECTORS: &str = include_str!("../../../../fixtures/session-v2.tsv");
type Client = Control<MockTransport, MockAudio, FakeClock>;

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}
fn context(epoch: u64) -> Context {
    Context {
        server: id(60),
        identity: id(90),
        epoch: id(epoch),
    }
}
fn keys() -> MockKey {
    MockKey {
        server: id(60),
        identity: id(90),
        locked: false,
    }
}
fn open() -> Client {
    Client::ready(
        context(7),
        id(10),
        &keys(),
        MockTransport::default(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap()
}
fn command(n: u64, intent: Intent) -> Command {
    Command {
        schema: SCHEMA,
        context: context(7),
        id: id(n),
        intent,
    }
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
    let submit = |client: &mut Client, intent| {
        client.submit(Command {
            context: event_context,
            ..command(a, intent)
        })
    };
    match action {
        "ready" => client.reconnect(event_context, id(a), &keys()),
        "tree" => client.replace_tree(event_context, sequence, &rooms()),
        "duplicate_tree" => client.replace_tree(event_context, sequence - 1, &rooms()),
        "permissions" => {
            use Capability::*;
            let (talk, broadcast) = match b {
                0 => (Denied, Denied),
                1 => (Available, Unsupported),
                2 => (Available, Available),
                _ => panic!(),
            };
            event(
                client,
                Update::Permissions(id(a), Permissions { talk, broadcast }),
            )
        }
        "allow" => event(client, Update::MicPermission(a == 1)),
        "press" => submit(client, Intent::Press),
        "release" => submit(client, Intent::Release),
        "interrupt" => {
            client.interrupt();
            Ok(())
        }
        "choose" => submit(client, Intent::ChooseSource),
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
        "ack" => event(client, Update::Ack(id(a), b == 1)),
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

fn capability(c: Capability) -> char {
    match c {
        Capability::Unknown => '?',
        Capability::Available => '+',
        Capability::Denied => '!',
        Capability::Unsupported => 'x',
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
        _ => panic!("unexpected receipt"),
    };
    format!(
        "{}:{}:{}:{outcome:?}",
        command.context.epoch, command.id, channel
    )
    .to_ascii_lowercase()
}

fn encode(client: &Client, error: u16) -> String {
    let state = client.snapshot();
    let v = state.view;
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
    let share = match v.share {
        Share::Off => "off".into(),
        Share::Choosing(n) => n.to_string(),
        Share::Live => "live".into(),
    };
    [
        error.to_string(),
        state.context.epoch.to_string(),
        state.revision.to_string(),
        format!("{:?}", v.phase).to_ascii_lowercase(),
        v.channel.map_or(0, Id::get).to_string(),
        state.tree_revision.to_string(),
        if tree.is_empty() { "-".into() } else { tree },
        format!(
            "{}{}",
            capability(v.permissions.talk),
            capability(v.permissions.broadcast)
        ),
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
    ]
    .join("\t")
}

fn replay() -> Vec<Snapshot> {
    let mut client = open();
    let mut trace = Vec::new();
    for (i, row) in VECTORS.lines().skip(1).enumerate() {
        let f: Vec<_> = row.split('\t').collect();
        assert_eq!(f.len(), 17);
        let n = |j: usize| f[j].parse::<u64>().unwrap();
        let cursor = client.snapshot().cursor();
        let error = if i == 0 {
            assert_eq!(&f[..4], &["7", "ready", "10", "0"]);
            0
        } else {
            input(&mut client, context(n(0)), f[1], n(2), n(3))
                .err()
                .map_or(0, |e| e as u16)
        };
        let state = client.snapshot();
        assert_eq!(state.schema, 2);
        assert_eq!(state.context, context(n(5)));
        let actual = encode(&client, error);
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
        trace.push(state);
    }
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

fn talker() -> Client {
    let mut client = open();
    input(&mut client, context(7), "permissions", 10, 2).unwrap();
    input(&mut client, context(7), "allow", 1, 0).unwrap();
    client.submit(command(1, Intent::Press)).unwrap();
    assert!(client.audio.capture(context(7), 42));
    client
}

#[test]
fn privacy_actions_purge_audio_before_return_even_under_backpressure() {
    for intent in [Intent::Mute, Intent::Release, Intent::Deafen(true)] {
        let mut client = talker();
        for i in 1..=16 {
            client
                .transport
                .enqueue(command(i, Intent::Move(id(40))))
                .unwrap();
        }
        assert_eq!(
            client.submit(command(2, Intent::Move(id(50)))),
            Err(Error::Busy)
        );
        client.submit(command(1, intent)).unwrap();
        assert!(!client.audio.capture(context(7), 43));
        assert!(!client.snapshot().view.microphone_open);
        client.submit(command(3, Intent::Deafen(false))).unwrap();
        assert!(!client.snapshot().view.microphone_open);
        client.submit(command(4, Intent::Press)).unwrap();
        assert_eq!(client.audio.take(context(7)), None);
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
        let mut client = talker();
        assert!(!client.audio.capture(context(6), 100));
        client.update(context(7), 3, update).unwrap();
        assert!(!client.snapshot().view.microphone_open);
        assert!(!client.audio.capture(context(7), 101));
        assert_eq!(client.audio.take(context(7)), None);
    }
    let mut client = talker();
    client.interrupt();
    client.audio.denied = true;
    assert_eq!(
        client.submit(command(2, Intent::Press)),
        Err(Error::MicDenied)
    );
    assert!(!client.snapshot().view.microphone_open);
    assert!(!client.audio.capture(context(7), 102));
}

#[test]
fn reject_stale_consent_and_never_transfer_between_rooms() {
    let mut client = talker();
    client.submit(command(2, Intent::ChooseSource)).unwrap();
    client
        .submit(command(
            3,
            Intent::Transfer {
                channel: id(10),
                file: id(88),
            },
        ))
        .unwrap();
    client.submit(command(4, Intent::Move(id(20)))).unwrap();
    assert_eq!(
        client.snapshot().view.transfer.unwrap().outcome,
        Outcome::Aborted
    );
    assert_eq!(
        client.update(context(7), 3, Update::BroadcastResult(id(2), true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.snapshot().view.share, Share::Off);
    assert!(!client.snapshot().view.microphone_open);
    client
        .update(context(7), 4, Update::Placement(id(30)))
        .unwrap();
    assert_eq!(
        client.update(context(7), 5, Update::Ack(id(4), true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.snapshot().view.channel, Some(id(30)));
    assert_eq!(client.snapshot().view.permissions, Permissions::default());
}

#[test]
fn overflow_resync_recovers_pending_outcome_and_fresh_deltas() {
    let mut client = open();
    let paused = client.snapshot().cursor();
    let write = command(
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
            .update(context(7), n, Update::MicPermission(n % 2 == 1))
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
        .update(context(7), 10_001, Update::Ack(id(1), true))
        .unwrap();
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Accepted
    );
    assert_eq!(client.transport.sent, 1);
}

#[test]
fn scoped_keys_identity_and_reconnect_never_replay_a_write() {
    let mut client = open();
    let mut ids = Ids::default();
    let mut key = keys();
    let mut cmd = command(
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
            ..context(7)
        },
        Context {
            identity: id(91),
            ..context(7)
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
    client.update(context(7), 1, Update::Lost).unwrap();
    key.locked = true;
    assert_eq!(
        client.reconnect(context(8), id(10), &key),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(client.snapshot().view.phase, Phase::Reconnecting);
    key.locked = false;
    assert_eq!(key.unlock(id(60), id(91)), Err(Error::KeyUnavailable));
    assert_eq!(
        client.reconnect(context(7), id(10), &key),
        Err(Error::Stale)
    );
    client.reconnect(context(8), id(10), &key).unwrap();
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
    assert_eq!(client.transport.disconnects, 2);
    assert_eq!(
        client.update(context(8), 1, Update::Lost),
        Err(Error::Closed)
    );
}

#[test]
fn tree_is_bounded_and_bad_updates_are_atomic() {
    let mut client = open();
    let old = client.snapshot().cursor();
    let rows = rooms();
    client.replace_tree(context(7), 1, &rows).unwrap();
    let current = client.snapshot();
    assert_eq!(client.tree(old), Err(Error::Stale));
    for (sequence, invalid) in
        (2..).zip([vec![rows[1]], vec![rows[0], rows[0]], vec![rows[0]; 4097]])
    {
        assert_eq!(
            client.replace_tree(context(7), sequence, &invalid),
            Err(Error::InvalidTree)
        );
        assert_eq!(
            client.replace_tree(context(7), sequence, &rows),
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
    client.replace_tree(context(7), 5, &large).unwrap();
    assert_eq!(client.tree(client.snapshot().cursor()).unwrap(), &large);
}

#[test]
fn pending_channel_text_cannot_follow_a_forced_move() {
    let mut client = open();
    client
        .submit(command(
            1,
            Intent::Send {
                target: Target::Channel(id(10)),
                draft: id(7),
            },
        ))
        .unwrap();
    client
        .update(context(7), 1, Update::Placement(id(20)))
        .unwrap();
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Uncertain
    );
    assert!(client.transport.queued.is_empty());
    assert_eq!(
        client.update(context(7), 2, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
}

#[test]
fn lost_move_ack_requires_fresh_placement_and_blocks_old_room_commands() {
    let mut client = talker();
    client.submit(command(2, Intent::Move(id(20)))).unwrap();
    client.clock.advance(ACK_TIMEOUT_MS);
    client.tick();
    let v = client.snapshot().view;
    assert_eq!(v.channel, None);
    assert_eq!(v.phase, Phase::Reconnecting);
    assert_eq!(v.movement.unwrap().outcome, Outcome::Uncertain);
    assert_eq!(
        client.submit(command(3, Intent::Press)),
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
    let mut client = open();
    for n in 1..=100 {
        let cmd = command(
            n,
            Intent::Send {
                target: Target::Server,
                draft: id(n),
            },
        );
        client.submit(cmd).unwrap();
        client
            .update(context(7), n, Update::Ack(id(n), n % 2 == 0))
            .unwrap();
        assert_eq!(client.transport.queued.len(), 0);
    }
    assert_eq!(client.transport.sent, 100);
    assert_eq!(client.transport.cancellations, 0);
}

#[test]
fn an_out_of_order_ack_cannot_confirm_a_future_submission() {
    let mut client = open();
    assert_eq!(
        client.update(context(7), 1, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
    client
        .submit(command(
            1,
            Intent::Send {
                target: Target::Server,
                draft: id(7),
            },
        ))
        .unwrap();
    assert_eq!(
        client.update(context(7), 1, Update::Ack(id(1), true)),
        Err(Error::Duplicate)
    );
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Pending
    );
}
