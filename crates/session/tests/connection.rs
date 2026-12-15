#![cfg(feature = "fixtures")]

use std::num::NonZeroU64;
use ts6_session::control::{
    Batch, Capability, Command, Context, Control, Error, Evidence, Intent, Outcome, Permissions,
    Phase, Receipt, Target, Update, SCHEMA,
};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

type Client = Control<MockTransport, MockAudio, FakeClock>;

fn join(room: NonZeroU64) -> (Client, Context, MockKey) {
    let context = Context::new(id(1), id(2), id(3));
    let key = MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    };
    let client = Control::ready(
        context,
        room,
        &key,
        MockTransport::default(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    assert!(!client.snapshot().view.microphone_open);
    let admitted = client.snapshot().context;
    (client, admitted, key)
}

fn receipt(command: Command, outcome: Outcome) -> Receipt {
    Receipt { command, outcome }
}

fn command(context: Context, request: u64, intent: Intent) -> Command {
    Command {
        schema: SCHEMA,
        context,
        id: id(request),
        intent,
    }
}

fn send(context: Context, request: u64, target: Target) -> Command {
    command(
        context,
        request,
        Intent::Send {
            target,
            draft: id(10 + request),
        },
    )
}

#[test]
fn replacement_ready_rejects_old_cursor_and_capture_at_the_same_revision() {
    let room = id(4);
    let authorized = || {
        let (mut client, scope, _) = join(room);
        let permissions = Permissions {
            talk: Capability::Available(Evidence::Synthetic),
            broadcast: Capability::Available(Evidence::Synthetic),
        };
        client
            .update(scope, 1, Update::Permissions(room, permissions))
            .unwrap();
        client
            .update(scope, 2, Update::MicPermission(true))
            .unwrap();
        client
    };
    let mut first = authorized();
    let old = first.snapshot();
    let delayed = command(old.context, 1, Intent::Press(old.view.capture_generation));
    first.close();

    let mut client = authorized();
    let now = client.snapshot();
    assert_eq!(now.revision, old.revision);
    let candidate = Context::new(old.context.server, old.context.identity, old.context.epoch);
    assert_eq!(client.update(candidate, 3, Update::Lost), Err(Error::Stale));
    assert_eq!(
        client.submit(send(candidate, 1, Target::Server)),
        Err(Error::Stale)
    );
    let batch = client.next_batch(old.cursor(), 1);
    let press = client.submit(delayed);
    assert_eq!(
        (batch, press, client.snapshot().view.microphone_open),
        (Batch::Resync, Err(Error::Stale), false)
    );
    assert_eq!(client.mock_audio().registration(), None);
    assert_eq!(client.tree(old.cursor()), Err(Error::Stale));
    assert_eq!(client.terminal_receipts(old.cursor()), Err(Error::Stale));
    for intent in [
        delayed.intent,
        Intent::ChooseSource(old.view.capture_generation),
    ] {
        assert_eq!(
            client.submit(command(now.context, 1, intent)),
            Err(Error::Stale)
        );
    }
    assert_eq!(client.snapshot(), now);
    client
        .submit(command(
            now.context,
            1,
            Intent::Press(now.view.capture_generation),
        ))
        .unwrap();
    assert!(client.snapshot().view.microphone_open);
}

#[test]
fn replacement_ready_isolates_reused_requests_and_observation_sequences() {
    let room = id(4);
    let (mut first, old, key) = join(room);
    let previous = send(old, 1, Target::Channel(room));
    first.submit(previous).unwrap();
    let delayed_ack = Update::Ack(previous.id, true);
    first.close();
    let old_receipt = first.snapshot().view.message.unwrap().identity();

    // Even passing a previously issued context back to ready must renew it.
    let mut client = Client::ready(
        old,
        room,
        &key,
        MockTransport::default(),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let scope = client.snapshot().context;
    let pending = send(scope, 1, Target::Server);
    client.submit(pending).unwrap();
    let before = client.snapshot();
    assert_eq!(client.update(old, 1, delayed_ack), Err(Error::Stale));
    assert_eq!(client.submit(previous), Err(Error::Stale));
    assert_eq!(
        client.update(old, 2, Update::Placement(id(5))),
        Err(Error::Stale)
    );
    assert_eq!(client.replace_tree(old, 3, &[]), Err(Error::Stale));
    assert_eq!(client.snapshot(), before);
    assert_eq!(client.mock_transport().queued.front(), Some(&pending));
    client
        .update(scope, 1, Update::Ack(pending.id, true))
        .unwrap();
    let accepted = receipt(pending, Outcome::Accepted);
    assert_eq!(client.snapshot().view.message, Some(accepted));
    assert_eq!(
        client.acknowledge_receipt(old_receipt),
        Err(Error::WrongTarget)
    );
    client.acknowledge_receipt(accepted.identity()).unwrap();
    assert!(client.mock_transport().queued.is_empty());
}

#[test]
fn reconnect_renews_scope_when_the_caller_edits_the_previous_epoch() {
    let room = id(4);
    let (mut client, mut previous, key) = join(room);
    client.update(previous, 1, Update::Lost).unwrap();
    previous.epoch = id(4);
    client.reconnect(previous, room, &key).unwrap();
    let scope = client.snapshot().context;
    assert_eq!(
        client.submit(send(previous, 1, Target::Server)),
        Err(Error::Stale)
    );
    assert_eq!(client.update(previous, 1, Update::Lost), Err(Error::Stale));
    client.submit(send(scope, 1, Target::Server)).unwrap();
    client.update(scope, 1, Update::Ack(id(1), true)).unwrap();
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Accepted
    );
}

#[test]
fn reconnect_discards_old_traffic_when_request_ids_are_reused() {
    let (mut room, mut other_room) = (id(4), id(5));
    let (mut client, context, key) = join(room);

    let mut pending = send(context, 1, Target::Channel(room));
    client.submit(pending).unwrap();

    for loss in 1..=30 {
        let previous = pending;
        client.update(previous.context, 1, Update::Lost).unwrap();
        let snapshot = client.snapshot();
        assert_eq!(snapshot.view.phase, Phase::Reconnecting);
        let lost = receipt(previous, Outcome::Uncertain);
        assert_eq!(
            client.terminal_receipts(snapshot.cursor()).unwrap(),
            &[lost]
        );
        client.acknowledge_receipt(lost.identity()).unwrap();
        assert!(client
            .terminal_receipts(client.snapshot().cursor())
            .unwrap()
            .is_empty());

        std::mem::swap(&mut room, &mut other_room);
        let epoch = id(previous.context.epoch.get() + 1);
        let candidate = Context::new(key.server, key.identity, epoch);
        client.reconnect(candidate, room, &key).unwrap();
        let context = client.snapshot().context;
        assert_eq!(context.epoch, epoch);
        assert_ne!(context, candidate);
        assert_eq!(client.mock_transport().disconnects, loss);
        assert_eq!(client.mock_transport().sent, loss);
        assert!(client.mock_transport().queued.is_empty());

        pending = send(context, 1, Target::Channel(room));
        client.submit(pending).unwrap();
        assert_eq!(client.submit(previous), Err(Error::Stale));
        assert_eq!(
            client.update(previous.context, 2, Update::Ack(previous.id, true)),
            Err(Error::Stale)
        );
        assert_eq!(
            client.update(previous.context, 3, Update::Placement(other_room)),
            Err(Error::Stale)
        );

        let view = client.snapshot().view;
        assert_eq!(view.phase, Phase::Ready);
        assert_eq!(view.channel, Some(room));
        assert_eq!(view.message, Some(receipt(pending, Outcome::Pending)));
        assert!(!view.microphone_open);
        assert_eq!(client.mock_audio().registration(), None);
        assert_eq!(client.mock_transport().sent, loss + 1);
        assert_eq!(client.mock_transport().queued.len(), 1);
        assert_eq!(client.mock_transport().queued.front(), Some(&pending));
    }

    client
        .update(pending.context, 1, Update::Ack(pending.id, true))
        .unwrap();
    assert_eq!(
        client.snapshot().view.message.unwrap().outcome,
        Outcome::Accepted
    );
    client
        .update(pending.context, 2, Update::Placement(other_room))
        .unwrap();
    let view = client.snapshot().view;
    assert_eq!(view.channel, Some(other_room));
    assert!(!view.microphone_open);
    assert_eq!(client.mock_audio().registration(), None);
    assert!(client.mock_transport().queued.is_empty());
}

#[test]
fn unsolicited_placement_preserves_peer_send_and_cancels_room_writes() {
    let (first, second, third) = (id(4), id(5), id(6));
    let (mut client, context, _) = join(first);
    let transfer = |request, channel| {
        command(
            context,
            request,
            Intent::Transfer {
                channel,
                file: id(8),
            },
        )
    };

    let peer = send(context, 1, Target::Peer(id(7)));
    let first_file = transfer(2, first);
    client.submit(peer).unwrap();
    client.submit(first_file).unwrap();
    client
        .update(context, 1, Update::Placement(second))
        .unwrap();
    let snapshot = client.snapshot();
    assert_eq!(snapshot.view.channel, Some(second));
    assert_eq!(snapshot.view.message, Some(receipt(peer, Outcome::Pending)));
    assert!(client
        .terminal_receipts(snapshot.cursor())
        .unwrap()
        .contains(&receipt(first_file, Outcome::Aborted)));
    assert_eq!(client.mock_transport().queued.len(), 1);
    assert_eq!(client.mock_transport().queued.front(), Some(&peer));
    assert_eq!(
        client.update(context, 2, Update::Ack(first_file.id, true)),
        Err(Error::WrongTarget)
    );
    client
        .update(context, 3, Update::Ack(peer.id, true))
        .unwrap();
    assert_eq!(
        client.snapshot().view.message,
        Some(receipt(peer, Outcome::Accepted))
    );

    let channel = send(context, 3, Target::Channel(second));
    let second_file = transfer(4, second);
    client.submit(channel).unwrap();
    client.submit(second_file).unwrap();
    let sent = client.mock_transport().sent;
    client.update(context, 4, Update::Placement(third)).unwrap();
    let snapshot = client.snapshot();
    assert_eq!(snapshot.view.channel, Some(third));
    let receipts = client.terminal_receipts(snapshot.cursor()).unwrap();
    assert!(receipts.contains(&receipt(channel, Outcome::Uncertain)));
    assert!(receipts.contains(&receipt(second_file, Outcome::Aborted)));
    assert!(client.mock_transport().queued.is_empty());
    assert_eq!(
        client.submit(send(context, 5, Target::Channel(second))),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.mock_transport().sent, sent);

    let fresh = send(context, 6, Target::Channel(third));
    client.submit(fresh).unwrap();
    assert_eq!(
        client.update(context, 5, Update::Ack(channel.id, true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(
        client.update(context, 6, Update::Ack(second_file.id, true)),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.mock_transport().queued.len(), 1);
    assert_eq!(client.mock_transport().queued.front(), Some(&fresh));
    client
        .update(context, 7, Update::Ack(fresh.id, true))
        .unwrap();
    let view = client.snapshot().view;
    assert_eq!(view.channel, Some(third));
    assert_eq!(view.message, Some(receipt(fresh, Outcome::Accepted)));
    assert!(client.mock_transport().queued.is_empty());
}
