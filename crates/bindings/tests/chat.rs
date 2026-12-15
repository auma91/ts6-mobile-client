use std::future::Future;
use std::num::NonZeroU64 as Id;
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use ts6_bindings::chat::{Error as ChatError, Incoming, Membership, Payloads, Peer, Scope};
use ts6_bindings::{Batch, Command, Context, Error, ReceiptId, Session, Update, SCHEMA};
use ts6_session::chat::{Payload, MAX_HISTORY, MAX_TEXT_BYTES};
use ts6_session::control::{
    Capability, Control, Evidence, Intent, Outcome, Phase, Target, ACK_TIMEOUT_MS, RECEIPT_CAPACITY,
};
use ts6_session::ports::mock::{MockAudio, MockKey};
use ts6_session::ports::{Clock, Transport};

const ALLOW: Capability = Capability::Available(Evidence::Synthetic);
const STALE: ChatError = ChatError::Control(Error::Stale);
const UNKNOWN: ChatError = ChatError::Control(Error::Unverified);
const CLOSED: ChatError = ChatError::Control(Error::Closed);

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

fn candidate(epoch: u64) -> Context {
    Context::new(id(1), id(2), id(epoch))
}

fn keys() -> MockKey {
    MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    }
}

#[derive(Default)]
struct Host {
    payloads: Payloads,
    sent: Mutex<Vec<Payload>>,
    fail_after_take: Mutex<Option<Error>>,
    terminal: bool,
    now: AtomicU64,
}

impl Clock for &Host {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }
}

impl Transport for &Host {
    fn enqueue(&mut self, command: Command) -> Result<(), Error> {
        if matches!(command.intent, Intent::Send { .. }) {
            let payload = self.payloads.take(command).expect("exact staged payload");
            assert!(self.payloads.take(command).is_none());
            self.sent.lock().unwrap().push(payload);
            if let Some(error) = self.fail_after_take.lock().unwrap().take() {
                return Err(error);
            }
        }
        Ok(())
    }
    fn complete(&mut self, _: Context, _: Id) {}
    fn cancel(&mut self, _: Context, _: Id) {}
    fn disconnect(&mut self, _: Context) {}
    fn terminal_failure(&self, _: Context) -> bool {
        self.terminal
    }
}

type Fixture<'a> = Session<&'a Host, MockAudio, &'a Host>;

fn open(host: &Host) -> Fixture<'_> {
    let control = Control::ready(
        candidate(1),
        id(4),
        &keys(),
        host,
        MockAudio::default(),
        host,
    )
    .unwrap();
    Session::open(control)
}

fn membership() -> Membership<'static> {
    const PEERS: &[Peer] = &[Peer {
        uid: Id::new(8).unwrap(),
        channel: Some(Id::new(4).unwrap()),
        send_private: ALLOW,
    }];
    Membership {
        local: id(7),
        peers: PEERS,
        send_server: ALLOW,
        send_channel: ALLOW,
    }
}

fn start(host: &Host) -> (Fixture<'_>, Scope) {
    let session = open(host);
    session.enable_chat(host.payloads.clone()).unwrap();
    let scope = session
        .chat_view(session.snapshot().cursor())
        .unwrap()
        .scope;
    session
        .replace_chat_membership(scope, id(1), membership())
        .unwrap();
    (session, scope)
}

fn incoming(text: &str) -> Incoming<'_> {
    Incoming {
        sender: id(8),
        recipient: Target::Peer(id(7)),
        text,
        echo: None,
    }
}

fn ready<F: Future>(future: F) -> F::Output {
    let Poll::Ready(result) = pin!(future).poll(&mut TaskContext::from_waker(Waker::noop())) else {
        panic!("expected ready")
    };
    result
}

#[test]
fn channel_text_route_tracks_permission_and_settled_placement() {
    let host = Host::default();
    let session = open(&host);
    assert!(session.channel_text_route().is_none());
    session.enable_chat(host.payloads.clone()).unwrap();

    let original = session.channel_text_route().unwrap();
    let cursor = session.snapshot().cursor();
    assert_eq!(original.context(), cursor.context);
    assert_eq!(original.channel(), id(4));
    assert_eq!(original.scope(), session.chat_view(cursor).unwrap().scope);
    assert!(!original.can_send());

    session
        .replace_chat_membership(original.scope(), id(1), membership())
        .unwrap();
    assert!(session.channel_text_route().unwrap().can_send());
    session
        .invalidate_chat_membership(original.scope(), id(2))
        .unwrap();
    let revoked = session.channel_text_route().unwrap();
    assert_eq!(revoked.scope(), original.scope());
    assert!(!revoked.can_send());
    session
        .replace_chat_membership(original.scope(), id(3), membership())
        .unwrap();

    let context = original.context();
    session
        .submit(Command {
            schema: SCHEMA,
            context,
            id: id(1),
            intent: Intent::Move(id(5)),
        })
        .unwrap();
    assert!(session.channel_text_route().is_none());
    session
        .update(context, 1, Update::MoveConfirmed(id(1), id(5)))
        .unwrap();
    assert_eq!(session.channel_text_route().unwrap().channel(), id(5));
    session
        .update(context, 2, Update::Placement(id(4)))
        .unwrap();
    let returned = session.channel_text_route().unwrap();
    assert_eq!(returned.channel(), original.channel());
    assert_ne!(returned.scope(), original.scope());
    assert!(!returned.can_send());
    assert_eq!(
        session.replace_chat_membership(original.scope(), id(4), membership()),
        Err(STALE)
    );

    assert_eq!(ready(session.close()).view.phase, Phase::Closed);
    assert!(session.channel_text_route().is_none());
}

#[test]
fn opt_in_preserves_control_cursor_and_returns_bounded_owned_redacted_text() {
    let host = Host::default();
    let session = open(&host);
    let cursor = session.snapshot().cursor();
    assert_eq!(
        session.chat_view(cursor).unwrap_err(),
        ChatError::Control(Error::Unsupported)
    );
    session.enable_chat(host.payloads.clone()).unwrap();
    let scope = session.chat_view(cursor).unwrap().scope;
    session
        .replace_chat_membership(scope, id(1), membership())
        .unwrap();
    assert_eq!(session.enable_chat(Payloads::default()), Err(Error::Busy));
    let mut subscriber = session.subscribe().unwrap();
    let mut wait = subscriber.next_batch(cursor, 1);
    let mut cx = TaskContext::from_waker(Waker::noop());
    assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
    let text = "synthetic private text";
    for n in 2..=MAX_HISTORY as u64 + 2 {
        session.receive_chat(scope, id(n), incoming(text)).unwrap();
    }
    let before = session.chat_view(cursor).unwrap();
    assert_eq!(before.messages.len(), MAX_HISTORY);
    let message = &before.messages[0];
    assert_eq!(message.sequence, id(3));
    assert_eq!(message.context, cursor.context);
    assert_eq!(message.sender, id(8));
    assert_eq!(message.conversation, Target::Peer(id(8)));
    assert_eq!(message.text, text);
    assert!(!format!("{before:?} {message:?}").contains(text));
    let draft = session
        .draft_chat(scope, Target::Channel(id(4)), text)
        .unwrap();
    let command = Command {
        schema: SCHEMA,
        context: cursor.context,
        id: id(1),
        intent: Intent::Send {
            target: Target::Channel(id(4)),
            draft,
        },
    };
    assert_eq!(session.submit(command), Err(Error::Unsupported));
    assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
    let receipt = session.send_chat(draft, id(1)).unwrap();
    assert!(matches!(ready(wait), Ok(Batch::Delta { from, .. }) if from == cursor));
    assert_eq!(session.chat_view(cursor).unwrap_err(), STALE);
    let view = session.chat_view(session.snapshot().cursor()).unwrap();
    let attempt = &view.attempts[0];
    assert_eq!(attempt.receipt.command, command);
    assert_eq!(attempt.receipt.identity(), receipt);
    assert_eq!(attempt.receipt.outcome, Outcome::Pending);
    assert_eq!(attempt.text, text);
    assert!(!format!("{view:?} {attempt:?}").contains(text));
    assert_eq!(subscriber.acknowledge_receipt(receipt), Err(Error::Busy));
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].command(), command);
    assert_eq!(sent[0].text(), text);
    assert!(before.attempts.is_empty());
}

#[test]
fn exact_release_keeps_accepted_text_until_echo_and_preserves_unrelated_receipts() {
    let host = Host::default();
    let (session, scope) = start(&host);
    let mut subscriber = session.subscribe().unwrap();
    let draft = session.draft_chat(scope, Target::Server, "local").unwrap();
    let first = session.send_chat(draft, id(1)).unwrap();
    let context = first.context;
    session
        .update(context, 1, Update::Ack(id(1), true))
        .unwrap();
    let second = session
        .draft_chat(scope, Target::Peer(id(8)), "denied")
        .unwrap();
    let second = session.send_chat(second, id(2)).unwrap();
    session
        .update(context, 2, Update::Ack(id(2), false))
        .unwrap();
    session
        .submit(Command {
            schema: SCHEMA,
            context,
            id: id(3),
            intent: Intent::Transfer {
                channel: id(4),
                file: id(10),
            },
        })
        .unwrap();
    session
        .update(context, 3, Update::Ack(id(3), true))
        .unwrap();
    let view = session.chat_view(session.snapshot().cursor()).unwrap();
    assert_eq!(view.attempts[0].receipt.outcome, Outcome::Accepted);
    assert_eq!(view.attempts[1].receipt.outcome, Outcome::Denied);
    subscriber
        .acknowledge_receipt(ReceiptId {
            context,
            request: id(3),
        })
        .unwrap();
    subscriber.acknowledge_receipt(first).unwrap();
    assert_eq!(
        subscriber.acknowledge_receipt(first),
        Err(Error::WrongTarget)
    );
    assert_eq!(
        session.recover().terminal_receipts,
        [view.attempts[1].receipt]
    );
    let cursor = session.snapshot().cursor();
    let released = session.chat_view(cursor).unwrap();
    assert_eq!(released.attempts.len(), 1);
    assert_eq!(released.accepted_without_echo[0].text, "local");
    session
        .receive_chat(
            scope,
            id(2),
            Incoming {
                sender: id(7),
                recipient: Target::Server,
                text: "local",
                echo: Some(first),
            },
        )
        .unwrap();
    let echoed = session.chat_view(cursor).unwrap();
    assert_eq!(echoed.messages[0].echo, Some(first));
    assert!(echoed.accepted_without_echo.is_empty());
    subscriber.acknowledge_receipt(second).unwrap();
    assert!(session.recover().terminal_receipts.is_empty());
}

#[test]
fn subscriber_releases_do_not_create_a_chat_history_gap() {
    let host = Host::default();
    let (session, scope) = start(&host);
    let context = session.snapshot().context;
    let mut subscriber = session.subscribe().unwrap();
    let draft = session.draft_chat(scope, Target::Server, "keep").unwrap();
    for n in 1..=RECEIPT_CAPACITY as u64 {
        session
            .submit(Command {
                schema: SCHEMA,
                context,
                id: id(n),
                intent: Intent::Transfer {
                    channel: id(4),
                    file: id(10),
                },
            })
            .unwrap();
        session
            .update(context, n, Update::Ack(id(n), true))
            .unwrap();
    }
    for receipt in session.recover().terminal_receipts {
        subscriber.acknowledge_receipt(receipt.identity()).unwrap();
    }
    session.interrupt().unwrap();
    session.send_chat(draft, id(100)).unwrap();
}

#[test]
fn invalid_text_feed_gap_and_placement_round_trip_fail_closed() {
    let host = Host::default();
    let (session, scope) = start(&host);
    let context = session.snapshot().context;
    assert_eq!(
        session.draft_chat(scope, Target::Server, &"x".repeat(MAX_TEXT_BYTES + 1)),
        Err(ChatError::InvalidText)
    );
    let draft = session
        .draft_chat(scope, Target::Peer(id(8)), "old")
        .unwrap();
    assert_eq!(
        session.receive_chat(scope, id(3), incoming("gap")),
        Err(ChatError::Gap)
    );
    assert_eq!(session.send_chat(draft, id(1)), Err(UNKNOWN));
    session
        .replace_chat_membership(scope, id(4), membership())
        .unwrap();
    session.invalidate_chat_membership(scope, id(5)).unwrap();
    assert_eq!(session.send_chat(draft, id(1)), Err(UNKNOWN));
    session
        .update(context, 1, Update::Placement(id(5)))
        .unwrap();
    session
        .update(context, 2, Update::Placement(id(4)))
        .unwrap();
    assert_eq!(
        session.replace_chat_membership(scope, id(6), membership()),
        Err(STALE)
    );
    assert_eq!(
        session.receive_chat(scope, id(7), incoming("late")),
        Err(STALE)
    );
    assert_eq!(session.send_chat(draft, id(1)), Err(STALE));
    assert!(session.discard_chat_draft(draft).unwrap());
    assert!(!session.discard_chat_draft(draft).unwrap());
    assert!(host.sent.lock().unwrap().is_empty());
}

#[test]
fn handoff_without_receipt_and_late_ack_cannot_replay_or_confirm_another_send() {
    let host = Host::default();
    let (session, scope) = start(&host);
    let cursor = session.snapshot().cursor();
    let mut subscriber = session.subscribe().unwrap();
    let draft = session.draft_chat(scope, Target::Server, "once").unwrap();
    *host.fail_after_take.lock().unwrap() = Some(Error::Busy);
    assert_eq!(
        session.send_chat(draft, id(1)),
        Err(ChatError::HandoffUncertain)
    );
    let view = session.chat_view(cursor).unwrap();
    let receipt = view.attempts[0].receipt;
    assert_eq!(receipt.outcome, Outcome::Uncertain);
    assert!(session.recover().terminal_receipts.is_empty());
    assert_eq!(
        session.send_chat(draft, id(2)),
        Err(ChatError::Control(Error::WrongTarget))
    );
    subscriber.acknowledge_receipt(receipt.identity()).unwrap();
    assert!(session.chat_view(cursor).unwrap().attempts.is_empty());
    let next = session.draft_chat(scope, Target::Server, "new").unwrap();
    assert_eq!(
        session.send_chat(next, id(1)),
        Err(ChatError::Control(Error::Duplicate))
    );
    let next = session.send_chat(next, id(2)).unwrap();
    assert_eq!(
        session.update(next.context, 1, Update::Ack(id(1), true)),
        Err(Error::WrongTarget)
    );
    host.now.store(ACK_TIMEOUT_MS, Ordering::Relaxed);
    assert_eq!(
        session.update(next.context, 2, Update::Ack(id(2), true)),
        Err(Error::WrongTarget)
    );
    let view = session.chat_view(session.snapshot().cursor()).unwrap();
    assert_eq!(view.attempts[0].receipt.outcome, Outcome::Uncertain);
    subscriber.acknowledge_receipt(next).unwrap();
    session
        .receive_chat(
            scope,
            id(2),
            Incoming {
                sender: id(7),
                recipient: Target::Server,
                text: "new",
                echo: Some(next),
            },
        )
        .unwrap();
    assert_eq!(host.sent.lock().unwrap().len(), 2);
}

#[test]
fn reconnect_requires_new_evidence_and_keeps_exact_receipts_with_reused_ids() {
    let host = Host::default();
    let (session, scope) = start(&host);
    let mut subscriber = session.subscribe().unwrap();
    let draft = session
        .draft_chat(scope, Target::Server, "original")
        .unwrap();
    let old = session.send_chat(draft, id(1)).unwrap();
    let stale = session
        .draft_chat(scope, Target::Server, "delayed")
        .unwrap();
    session.update(old.context, 1, Update::Lost).unwrap();
    assert_eq!(
        session.receive_chat(scope, id(2), incoming("late")),
        Err(STALE)
    );
    assert_eq!(session.send_chat(stale, id(2)), Err(STALE));
    assert_eq!(
        session.reconnect(candidate(1), id(4), &keys()),
        Err(Error::Stale)
    );
    session.reconnect(candidate(2), id(4), &keys()).unwrap();
    let view = session.chat_view(session.snapshot().cursor()).unwrap();
    assert_eq!(view.attempts[0].receipt.outcome, Outcome::Uncertain);
    assert_ne!(scope, view.scope);
    assert_eq!(
        session.replace_chat_membership(scope, id(2), membership()),
        Err(STALE)
    );
    let fresh = session
        .draft_chat(view.scope, Target::Server, "new")
        .unwrap();
    assert_eq!(session.send_chat(fresh, id(1)), Err(UNKNOWN));
    session
        .replace_chat_membership(view.scope, id(1), membership())
        .unwrap();
    assert_eq!(session.send_chat(stale, id(1)), Err(STALE));
    let new = session.send_chat(fresh, id(1)).unwrap();
    assert_eq!(
        session.update(old.context, 2, Update::Ack(id(1), true)),
        Err(Error::Stale)
    );
    subscriber.acknowledge_receipt(old).unwrap();
    let view = session.chat_view(session.snapshot().cursor()).unwrap();
    assert_eq!(view.attempts.len(), 1);
    assert_eq!(view.attempts[0].receipt.identity(), new);
    assert_eq!(view.attempts[0].receipt.outcome, Outcome::Pending);
    assert_eq!(host.sent.lock().unwrap().len(), 2);
}

#[test]
fn terminal_loss_during_handoff_closes_without_fabricating_a_receipt() {
    let host = Host {
        fail_after_take: Mutex::new(Some(Error::Closed)),
        terminal: true,
        ..Host::default()
    };
    let (session, scope) = start(&host);
    let mut subscriber = session.subscribe().unwrap();
    let draft = session
        .draft_chat(scope, Target::Server, "ambiguous")
        .unwrap();
    let cursor = session.snapshot().cursor();
    let mut wait = subscriber.next_batch(cursor, 1);
    assert!(Pin::new(&mut wait)
        .poll(&mut TaskContext::from_waker(Waker::noop()))
        .is_pending());
    assert_eq!(
        session.send_chat(draft, id(1)),
        Err(ChatError::HandoffUncertain)
    );
    assert_eq!(ready(wait), Err(Error::Closed));
    let recovery = session.recover();
    assert_eq!(recovery.snapshot.view.phase, Phase::Closed);
    assert!(recovery.terminal_receipts.is_empty());
    assert_eq!(
        session.chat_view(recovery.snapshot.cursor()).unwrap_err(),
        CLOSED
    );
    assert_eq!(session.send_chat(draft, id(2)), Err(CLOSED));
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

#[test]
fn competing_sends_admit_once_wake_the_waiter_and_close_retires_chat() {
    #[derive(Default)]
    struct Signal(AtomicU64);
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let host = Host::default();
    let (session, scope) = start(&host);
    let mut subscriber = session.subscribe().unwrap();
    let cursor = session.snapshot().cursor();
    let mut wait = subscriber.next_batch(cursor, 1);
    let signal = Arc::new(Signal::default());
    let waker = Waker::from(signal.clone());
    let mut cx = TaskContext::from_waker(&waker);
    assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
    let draft = session.draft_chat(scope, Target::Server, "once").unwrap();
    assert_eq!(signal.0.load(Ordering::Relaxed), 0);
    let sends = std::thread::scope(|threads| {
        let first = threads.spawn(|| session.send_chat(draft, id(1)));
        let second = session.send_chat(draft, id(2));
        [first.join().unwrap(), second]
    });
    assert_eq!(sends.iter().filter(|result| result.is_ok()).count(), 1);
    let sent = sends.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(signal.0.load(Ordering::Relaxed), 1);
    assert!(matches!(ready(wait), Ok(Batch::Delta { .. })));
    let mut wait = subscriber.next_batch(session.snapshot().cursor(), 1);
    assert!(Pin::new(&mut wait).poll(&mut cx).is_pending());
    let closed = ready(session.close());
    assert_eq!(closed.view.phase, Phase::Closed);
    assert_eq!(signal.0.load(Ordering::Relaxed), 2);
    assert_eq!(ready(wait), Err(Error::Closed));
    assert_eq!(session.chat_view(closed.cursor()).unwrap_err(), CLOSED);
    assert_eq!(
        session.receive_chat(scope, id(2), incoming("late")),
        Err(CLOSED)
    );
    assert_eq!(session.send_chat(draft, id(3)), Err(CLOSED));
    assert_eq!(
        session.enable_chat(host.payloads.clone()),
        Err(Error::Closed)
    );
    let recovery = session.recover();
    assert_eq!(recovery.terminal_receipts[0].identity(), sent);
    assert_eq!(recovery.terminal_receipts[0].outcome, Outcome::Uncertain);
    subscriber.acknowledge_receipt(sent).unwrap();
    assert!(session.recover().terminal_receipts.is_empty());
    assert_eq!(host.sent.lock().unwrap().len(), 1);
}

mod driver {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::net::SocketAddr;
    use ts6_session::ports::mock::FakeClock;
    use ts6_session::ports::KeyPort;
    use ts6_session::transport::{
        Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
        Frame, Incoming as Input, KeyRequest, PeerFingerprint, SetupToken, VerifiedPeer,
    };

    fn address() -> SocketAddr {
        ([192, 0, 2, 1], 9987).into()
    }

    #[derive(Default)]
    struct Wire {
        host: Host,
        frame: Cell<Option<Frame>>,
    }

    impl Backend for &Wire {
        type Resolution = Attempt;
        type Connection = Id;
        type Request = ();

        fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
            Ok(attempt)
        }
        fn poll_resolution(
            &mut self,
            op: &mut Attempt,
        ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
            Poll::Ready(Ok((*op, address())))
        }
        fn acquire(&mut self, epoch: Id, _: SocketAddr) -> Result<Id, Failure> {
            Ok(epoch)
        }
        fn poll_peer(&mut self, epoch: &mut Id) -> Poll<Result<AuthenticatedPeer, Failure>> {
            Poll::Ready(Ok(AuthenticatedPeer {
                server: id(1),
                epoch: *epoch,
                endpoint: address(),
                fingerprint: PeerFingerprint::new([1; 32]),
            }))
        }
        fn authenticate(&mut self, _: &mut Id, _: &Authentication) -> Result<(), Failure> {
            Ok(())
        }
        fn bind_context(&mut self, _: &mut Id, _: Context) {}
        fn poll_frame(&mut self, _: &mut Id) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
            self.frame
                .take()
                .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
        }
        fn send(&mut self, _: &mut Id, command: Command) -> Result<(), Error> {
            (&self.host).enqueue(command)
        }
        fn quit(&mut self, _: &mut Id, _: u64) -> Result<(), Failure> {
            Ok(())
        }
        fn poll_quit(&mut self, _: &mut Id) -> Poll<Result<(), Failure>> {
            Poll::Ready(Ok(()))
        }
    }

    struct Keys(VerifiedPeer);
    impl KeyPort for Keys {
        fn unlock(&self, _: Id, _: Id) -> Result<Id, Error> {
            Err(Error::Unverified)
        }
        fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
            assert!(self.0.matches(token));
            Ok(())
        }
        fn unlock_for_connection(&self, request: &KeyRequest) -> Result<Id, Error> {
            assert!(request.matches(&self.0));
            Ok(request.context().identity)
        }
    }

    fn synchronize(driver: &mut Driver<&Wire, FakeClock>, wire: &Wire, context: Context) -> Keys {
        driver.start(context, None).unwrap();
        assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
        driver.approve(context, address()).unwrap();
        assert!(matches!(driver.poll(), Some((_, Event::Verified))));
        let keys = Keys(driver.take_verified_peer(context).unwrap());
        driver.authenticate(context, &keys).unwrap();
        wire.frame.set(Some(Frame {
            context,
            sequence: 1,
            incoming: Input::Admitted,
        }));
        assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
        wire.frame.set(Some(Frame {
            context,
            sequence: 2,
            incoming: Input::Synchronized(id(4)),
        }));
        assert!(matches!(driver.poll(), Some((_, Event::Ready(_)))));
        keys
    }

    #[test]
    fn driver_handoff_preserves_attempts_and_resets_feed_only_after_admission() {
        let wire = Wire::default();
        let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
        let keys = synchronize(&mut port.borrow_mut(), &wire, candidate(1));
        let session = Session::open_driver(
            &port,
            candidate(1),
            &keys,
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        session.enable_chat(wire.host.payloads.clone()).unwrap();
        let scope = session
            .chat_view(session.snapshot().cursor())
            .unwrap()
            .scope;
        session
            .replace_chat_membership(scope, id(1), membership())
            .unwrap();
        let draft = session.draft_chat(scope, Target::Server, "old").unwrap();
        let old = session.send_chat(draft, id(1)).unwrap();
        wire.frame.set(Some(Frame {
            context: old.context,
            sequence: 3,
            incoming: Input::Update(Update::Lost),
        }));
        let Some((context, Event::Update(seq, update))) = port.borrow_mut().poll() else {
            panic!("missing loss");
        };
        session.update(context, seq, update).unwrap();
        let keys = synchronize(&mut port.borrow_mut(), &wire, candidate(2));
        let borrowed = port.borrow();
        assert_eq!(
            session.reconnect_driver(&port, candidate(2), &keys),
            Err(Error::Busy)
        );
        assert_eq!(session.snapshot().context, old.context);
        drop(borrowed);
        session
            .reconnect_driver(&port, candidate(2), &keys)
            .unwrap();
        let view = session.chat_view(session.snapshot().cursor()).unwrap();
        assert_eq!(view.attempts[0].receipt.identity(), old);
        assert_eq!(view.attempts[0].receipt.outcome, Outcome::Uncertain);
        assert_eq!(
            session.receive_chat(scope, id(2), incoming("late")),
            Err(STALE)
        );
        let draft = session
            .draft_chat(view.scope, Target::Server, "new")
            .unwrap();
        assert_eq!(session.send_chat(draft, id(1)), Err(UNKNOWN));
        session
            .replace_chat_membership(view.scope, id(1), membership())
            .unwrap();
        let fresh = session.send_chat(draft, id(1)).unwrap();
        assert_ne!(old.context, fresh.context);
        assert_eq!(wire.host.sent.lock().unwrap().len(), 2);
    }
}
