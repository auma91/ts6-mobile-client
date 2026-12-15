use std::num::NonZeroU64 as Id;
use std::sync::Mutex;
use ts6_bindings::chat::{
    Error as ChatError, Incoming, Membership, Message, Payloads, Peer, Scope,
};
use ts6_bindings::{Command, Context, Error, ReceiptId, Session, Update};
use ts6_session::chat::Payload;
use ts6_session::control::{Capability, Control, Evidence, Intent, Outcome, Target};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey};
use ts6_session::ports::Transport;

const ALICE: Id = Id::new(7).unwrap();
const BOB: Id = Id::new(8).unwrap();
const ROOM: Id = Id::new(4).unwrap();

#[derive(Default)]
struct Wire {
    payloads: Payloads,
    sent: Mutex<Vec<Payload>>,
}

impl Transport for &Wire {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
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
    let scope = session
        .chat_view(session.snapshot().cursor())
        .unwrap()
        .scope;
    session
        .replace_chat_membership(
            scope,
            id(1),
            Membership {
                local,
                peers: &[Peer {
                    uid: remote,
                    channel: Some(ROOM),
                    send_private: Capability::Available(Evidence::Synthetic),
                }],
                send_server: Capability::Unknown,
                send_channel: Capability::Unknown,
            },
        )
        .unwrap();
    scope
}

fn send(session: &PeerSession<'_>, scope: Scope, to: Id, text: &str, request: u64) -> ReceiptId {
    let draft = session.draft_chat(scope, Target::Peer(to), text).unwrap();
    session.send_chat(draft, id(request)).unwrap()
}

fn assert_private(message: &Message, context: Context, sequence: u64, sender: Id, text: &str) {
    assert_eq!(message.context, context);
    assert_eq!(message.sequence, id(sequence));
    assert_eq!(message.sender, sender);
    assert_eq!(message.conversation, Target::Peer(sender));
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
