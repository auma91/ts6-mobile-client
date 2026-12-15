use std::num::NonZeroU64 as Id;
use std::sync::Mutex;
use ts6_bindings::chat::{
    Error as ChatError, Incoming, Membership, Message, Payloads, Peer, Scope,
};
use ts6_bindings::{Command, Context, Error, ReceiptId, Session, Update, SCHEMA};
use ts6_session::chat::Payload;
use ts6_session::control::{Capability, Control, Evidence, Intent, Outcome, Target};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey};
use ts6_session::ports::Transport;

const ALICE: Id = Id::new(7).unwrap();
const BOB: Id = Id::new(8).unwrap();
const ROOM: Id = Id::new(4).unwrap();
const NEXT_ROOM: Id = Id::new(5).unwrap();
const ALLOW: Capability = Capability::Available(Evidence::Synthetic);

#[derive(Default)]
struct Wire {
    payloads: Payloads,
    sent: Mutex<Vec<Payload>>,
}

impl Transport for &Wire {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        if matches!(command.intent, Intent::Move(_)) {
            return Ok(());
        }
        let payload = self.payloads.take(command).expect("exact staged payload");
        self.sent.lock().unwrap().push(payload);
        Ok(())
    }

    fn complete(&mut self, _: Context, _: Id) {}
    fn cancel(&mut self, _: Context, _: Id) {}
    fn disconnect(&mut self, _: Context) {}
}

impl Wire {
    fn deliver(
        &self,
        index: usize,
        sender: Id,
        receiver: &PeerSession<'_>,
        scope: Scope,
        sequence: u64,
    ) -> Result<(), ChatError> {
        let sent = self.sent.lock().unwrap();
        let payload = &sent[index];
        let Intent::Send { target, .. } = payload.command().intent else {
            panic!("expected a captured chat send");
        };
        receiver.receive_chat(
            scope,
            id(sequence),
            Incoming {
                sender,
                recipient: target,
                text: payload.text(),
                echo: None,
            },
        )
    }
}

type PeerSession<'a> = Session<&'a Wire, MockAudio, FakeClock>;

fn id(value: u64) -> Id {
    Id::new(value).unwrap()
}

fn open<'a>(wire: &'a Wire, keys: &MockKey) -> PeerSession<'a> {
    let control = Control::ready(
        Context::new(keys.server, keys.identity, id(1)),
        ROOM,
        keys,
        wire,
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let session = Session::open(control);
    session.enable_chat(wire.payloads.clone()).unwrap();
    session
}

fn register(session: &PeerSession<'_>, local: Id, remote: Id) -> Scope {
    register_membership(session, 1, local, remote, ROOM, Capability::Unknown)
}

fn register_membership(
    session: &PeerSession<'_>,
    sequence: u64,
    local: Id,
    remote: Id,
    remote_room: Id,
    send_channel: Capability,
) -> Scope {
    let scope = session
        .chat_view(session.snapshot().cursor())
        .unwrap()
        .scope;
    session
        .replace_chat_membership(
            scope,
            id(sequence),
            Membership {
                local,
                peers: &[Peer {
                    uid: remote,
                    channel: Some(remote_room),
                    send_private: ALLOW,
                }],
                send_server: Capability::Unknown,
                send_channel,
            },
        )
        .unwrap();
    scope
}

fn send(session: &PeerSession<'_>, scope: Scope, to: Id, text: &str, request: u64) -> ReceiptId {
    send_to(session, scope, Target::Peer(to), text, request)
}

fn send_to(
    session: &PeerSession<'_>,
    scope: Scope,
    target: Target,
    text: &str,
    request: u64,
) -> ReceiptId {
    let draft = session.draft_chat(scope, target, text).unwrap();
    session.send_chat(draft, id(request)).unwrap()
}

fn assert_private(message: &Message, context: Context, sequence: u64, sender: Id, text: &str) {
    assert_message(
        message,
        context,
        sequence,
        sender,
        Target::Peer(sender),
        text,
    );
}

fn assert_message(
    message: &Message,
    context: Context,
    sequence: u64,
    sender: Id,
    conversation: Target,
    text: &str,
) {
    assert_eq!(message.context, context);
    assert_eq!(message.sequence, id(sequence));
    assert_eq!(message.sender, sender);
    assert_eq!(message.conversation, conversation);
    assert_eq!(message.text, text);
    assert_eq!(message.echo, None);
}

#[test]
fn private_chat_between_session_owners_does_not_replay_after_lost_ack() {
    let alice_wire = Wire::default();
    let bob_wire = Wire::default();
    let alice_keys = MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    };
    let bob_keys = MockKey {
        identity: id(3),
        ..alice_keys
    };
    let alice = open(&alice_wire, &alice_keys);
    let bob = open(&bob_wire, &bob_keys);
    let alice_scope = register(&alice, ALICE, BOB);
    let bob_scope = register(&bob, BOB, ALICE);
    let alice_text = "Hello from Alice 👋";
    let bob_text = "Reply from Bob";
    let fresh_text = "Fresh after reconnect";

    // Bob receives the send, but Alice never receives its ACK.
    let lost = send(&alice, alice_scope, BOB, alice_text, 1);
    alice_wire.deliver(0, ALICE, &bob, bob_scope, 2).unwrap();
    assert_eq!(
        alice_wire.deliver(0, ALICE, &bob, bob_scope, 2),
        Err(ChatError::Control(Error::Duplicate))
    );
    let reply = send(&bob, bob_scope, ALICE, bob_text, 1);
    bob_wire.deliver(0, BOB, &alice, alice_scope, 2).unwrap();
    bob.update(reply.context, 1, Update::Ack(reply.request, true))
        .unwrap();

    alice.update(lost.context, 1, Update::Lost).unwrap();
    alice
        .reconnect(
            Context::new(alice_keys.server, alice_keys.identity, id(2)),
            ROOM,
            &alice_keys,
        )
        .unwrap();
    let resumed = register(&alice, ALICE, BOB);
    assert_ne!(resumed, alice_scope);
    let restored = alice.chat_view(alice.snapshot().cursor()).unwrap();
    assert_eq!(restored.attempts.len(), 1);
    assert_eq!(restored.attempts[0].receipt.identity(), lost);
    assert_eq!(restored.attempts[0].receipt.outcome, Outcome::Uncertain);
    assert_eq!(restored.attempts[0].text, alice_text);
    assert_eq!(alice_wire.sent.lock().unwrap().len(), 1);
    assert_eq!(bob_wire.sent.lock().unwrap().len(), 1);

    // An old callback cannot consume sequence 2 in the new feed.
    assert_eq!(
        bob_wire.deliver(0, BOB, &alice, alice_scope, 2),
        Err(ChatError::Control(Error::Stale))
    );
    let fresh = send(&bob, bob_scope, ALICE, fresh_text, 2);
    bob_wire.deliver(1, BOB, &alice, resumed, 2).unwrap();
    bob.update(fresh.context, 2, Update::Ack(fresh.request, true))
        .unwrap();

    let alice_view = alice.chat_view(alice.snapshot().cursor()).unwrap();
    assert_eq!(alice_view.messages.len(), 2);
    assert_private(&alice_view.messages[0], lost.context, 2, BOB, bob_text);
    assert_private(
        &alice_view.messages[1],
        alice.snapshot().context,
        2,
        BOB,
        fresh_text,
    );
    let bob_view = bob.chat_view(bob.snapshot().cursor()).unwrap();
    assert_eq!(bob_view.messages.len(), 1);
    assert_private(&bob_view.messages[0], reply.context, 2, ALICE, alice_text);
    assert_eq!(bob_view.attempts.len(), 2);
    assert_eq!(bob_view.attempts[0].receipt.outcome, Outcome::Accepted);
    assert_eq!(bob_view.attempts[1].receipt.outcome, Outcome::Accepted);
    assert_eq!(alice_wire.sent.lock().unwrap().len(), 1);
    assert_eq!(bob_wire.sent.lock().unwrap().len(), 2);
}

fn confirm_move(session: &PeerSession<'_>, channel: Id, request: u64, sequence: u64) {
    let context = session.snapshot().context;
    session
        .submit(Command {
            schema: SCHEMA,
            context,
            id: id(request),
            intent: Intent::Move(channel),
        })
        .unwrap();
    session
        .update(
            context,
            sequence,
            Update::MoveConfirmed(id(request), channel),
        )
        .unwrap();
    let view = session.snapshot().view;
    assert_eq!(view.channel, Some(channel));
    assert_eq!(view.movement.unwrap().outcome, Outcome::Accepted);
}

#[test]
fn channel_chat_between_session_owners_rejects_delivery_across_a_move() {
    let alice_wire = Wire::default();
    let bob_wire = Wire::default();
    let alice_keys = MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    };
    let bob_keys = MockKey {
        identity: id(3),
        ..alice_keys
    };
    let alice = open(&alice_wire, &alice_keys);
    let bob = open(&bob_wire, &bob_keys);
    let alice_context = alice.snapshot().context;
    let bob_context = bob.snapshot().context;
    let alice_scope = register_membership(&alice, 1, ALICE, BOB, ROOM, ALLOW);
    let bob_scope = register_membership(&bob, 1, BOB, ALICE, ROOM, ALLOW);
    let old_room = Target::Channel(ROOM);
    let new_room = Target::Channel(NEXT_ROOM);

    let alice_text = "Alice in the first room";
    let bob_text = "Bob in the first room";
    let sent = send_to(&alice, alice_scope, old_room, alice_text, 1);
    alice_wire.deliver(0, ALICE, &bob, bob_scope, 2).unwrap();
    alice
        .update(sent.context, 1, Update::Ack(sent.request, true))
        .unwrap();
    let sent = send_to(&bob, bob_scope, old_room, bob_text, 1);
    bob_wire.deliver(0, BOB, &alice, alice_scope, 2).unwrap();
    bob.update(sent.context, 1, Update::Ack(sent.request, true))
        .unwrap();

    let delayed = send_to(&bob, bob_scope, old_room, "Delayed from the first room", 2);
    bob.update(delayed.context, 2, Update::Ack(delayed.request, true))
        .unwrap();
    confirm_move(&alice, NEXT_ROOM, 2, 2);
    let alice_moved = register_membership(&alice, 3, ALICE, BOB, ROOM, ALLOW);
    let bob_stayed = register_membership(&bob, 3, BOB, ALICE, NEXT_ROOM, ALLOW);
    assert_ne!(alice_moved, alice_scope);

    // A delayed callback keeps its original scope and must leave sequence 4 free.
    assert_eq!(
        bob_wire.deliver(1, BOB, &alice, alice_scope, 4),
        Err(ChatError::Control(Error::Stale))
    );
    assert_eq!(
        bob_wire.deliver(1, BOB, &alice, alice_moved, 4),
        Err(ChatError::Control(Error::WrongTarget))
    );
    // Bob is still in the target room, but his fresh membership places Alice elsewhere.
    assert_eq!(
        alice_wire.deliver(0, ALICE, &bob, bob_stayed, 4),
        Err(ChatError::Control(Error::WrongTarget))
    );

    confirm_move(&bob, NEXT_ROOM, 3, 3);
    let alice_together = register_membership(&alice, 5, ALICE, BOB, NEXT_ROOM, ALLOW);
    let bob_together = register_membership(&bob, 5, BOB, ALICE, NEXT_ROOM, ALLOW);
    let alice_fresh = "Alice in the next room";
    let bob_fresh = "Bob in the next room";
    send_to(&alice, alice_together, new_room, alice_fresh, 3);
    alice_wire.deliver(1, ALICE, &bob, bob_together, 6).unwrap();
    send_to(&bob, bob_together, new_room, bob_fresh, 4);
    bob_wire.deliver(2, BOB, &alice, alice_together, 6).unwrap();

    let alice_view = alice.chat_view(alice.snapshot().cursor()).unwrap();
    assert_eq!(alice_view.messages.len(), 2);
    assert_message(
        &alice_view.messages[0],
        alice_context,
        2,
        BOB,
        old_room,
        bob_text,
    );
    assert_message(
        &alice_view.messages[1],
        alice_context,
        6,
        BOB,
        new_room,
        bob_fresh,
    );
    let bob_view = bob.chat_view(bob.snapshot().cursor()).unwrap();
    assert_eq!(bob_view.messages.len(), 2);
    assert_message(
        &bob_view.messages[0],
        bob_context,
        2,
        ALICE,
        old_room,
        alice_text,
    );
    assert_message(
        &bob_view.messages[1],
        bob_context,
        6,
        ALICE,
        new_room,
        alice_fresh,
    );
    assert_eq!(alice_wire.sent.lock().unwrap().len(), 2);
    assert_eq!(bob_wire.sent.lock().unwrap().len(), 3);
}
