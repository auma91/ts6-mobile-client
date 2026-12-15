#![cfg(feature = "fixtures")]

use std::num::NonZeroU64;
use ts6_session::control::{
    Command, Context, Control, Error, Intent, Outcome, Phase, Receipt, Target, Update, SCHEMA,
};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

type Client = Control<MockTransport, MockAudio, FakeClock>;

fn join(room: NonZeroU64) -> (Client, Context, MockKey) {
    let context = Context {
        server: id(1),
        identity: id(2),
        epoch: id(3),
    };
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
    (client, context, key)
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
        let context = Context {
            epoch: id(previous.context.epoch.get() + 1),
            ..previous.context
        };
        client.reconnect(context, room, &key).unwrap();
        assert_eq!(client.snapshot().context, context);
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
