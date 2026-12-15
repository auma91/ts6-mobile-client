use super::{candidate, fixture, id, keys, ready, send};
use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::task::Poll;
use ts6_bindings::{Command, Context, Cursor, Error, Room, Session, Update};
use ts6_session::control::{Capability, Evidence, Outcome, Permissions, Phase as SessionPhase};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey};
use ts6_session::ports::KeyPort;
use ts6_session::transport::welcome::Welcome;
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
    Frame, Incoming, KeyRequest, PeerFingerprint, Phase, SetupToken, VerifiedPeer,
};
use ts6_store::{Scope, Store};

#[path = "welcome_members.rs"]
mod welcome_members;

#[derive(Default)]
struct Wire {
    fingerprint: Cell<Option<PeerFingerprint>>,
    setup: Cell<Option<SetupToken>>,
    registration: Cell<Option<Context>>,
    queued: Cell<Option<Frame>>,
    first_bound_update: Cell<Option<(u64, Update)>>,
    sent: Cell<Option<Command>>,
}

fn address() -> SocketAddr {
    ([192, 0, 2, 1], 9987).into()
}

impl Backend for &Wire {
    type Resolution = Attempt;
    type Connection = NonZeroU64;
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

    fn acquire(&mut self, epoch: NonZeroU64, endpoint: SocketAddr) -> Result<NonZeroU64, Failure> {
        assert_eq!(endpoint, address());
        Ok(epoch)
    }

    fn poll_peer(&mut self, epoch: &mut NonZeroU64) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            server: candidate().server,
            epoch: *epoch,
            endpoint: address(),
            fingerprint: self
                .fingerprint
                .get()
                .unwrap_or(PeerFingerprint::new([1; 32])),
        }))
    }

    fn authenticate(
        &mut self,
        epoch: &mut NonZeroU64,
        authentication: &Authentication,
    ) -> Result<(), Failure> {
        let context = authentication.context();
        assert_eq!(authentication.handle(), context.identity);
        assert_eq!(*epoch, context.epoch);
        self.setup.set(Some(authentication.token()));
        self.registration.set(None);
        Ok(())
    }

    fn bind_context(&mut self, epoch: &mut NonZeroU64, issued: Context) {
        assert_eq!(*epoch, issued.epoch);
        assert_eq!(self.registration.replace(Some(issued)), None);
        if let Some((sequence, update)) = self.first_bound_update.take() {
            assert_eq!(
                self.queued.replace(Some(Frame {
                    context: issued,
                    sequence,
                    incoming: Incoming::Update(update),
                })),
                None
            );
        }
    }

    fn poll_frame(&mut self, _: &mut NonZeroU64) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        self.queued
            .take()
            .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }

    fn send(&mut self, _: &mut NonZeroU64, command: Command) -> Result<(), Error> {
        assert_eq!(self.registration.get(), Some(command.context));
        assert_eq!(self.sent.replace(Some(command)), None);
        Ok(())
    }

    fn quit(&mut self, _: &mut NonZeroU64, _: u64) -> Result<(), Failure> {
        Ok(())
    }

    fn poll_quit(&mut self, _: &mut NonZeroU64) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

type Port<'a> = RefCell<Driver<&'a Wire, FakeClock>>;

struct FixtureKeys {
    peer: VerifiedPeer,
    local: MockKey,
}

impl KeyPort for FixtureKeys {
    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, Error> {
        Err(Error::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        if self.peer.matches(token) && self.peer.fingerprint() == PeerFingerprint::new([1; 32]) {
            Ok(())
        } else {
            Err(Failure::Stale)
        }
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, Error> {
        if !request.matches(&self.peer) {
            return Err(Error::Stale);
        }
        self.local.unlock_for_attempt(request.context())
    }
}

fn verify(driver: &mut Driver<&Wire, FakeClock>, context: Context) -> VerifiedPeer {
    driver.start(context, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(context, address()).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    driver.take_verified_peer(context).unwrap()
}

fn authenticate(driver: &mut Driver<&Wire, FakeClock>, context: Context) -> FixtureKeys {
    let key = FixtureKeys {
        peer: verify(driver, context),
        local: keys(context),
    };
    driver.authenticate(context, &key).unwrap();
    key
}

fn finish_setup(driver: &mut Driver<&Wire, FakeClock>, wire: &Wire, context: Context) {
    wire.queued.set(Some(Frame {
        context,
        sequence: 1,
        incoming: Incoming::Admitted,
    }));
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    wire.queued.set(Some(Frame {
        context,
        sequence: 2,
        incoming: Incoming::Synchronized(id(4)),
    }));
    assert!(
        matches!(driver.poll(), Some((scope, Event::Ready(channel))) if scope == context && channel == id(4))
    );
}

fn synchronize(port: &Port<'_>, wire: &Wire, context: Context) -> FixtureKeys {
    let mut driver = port.borrow_mut();
    let key = authenticate(&mut driver, context);
    finish_setup(&mut driver, wire, context);
    key
}

fn open<'a, 'b>(port: &'a Port<'b>, wire: &Wire) -> Session<&'a Port<'b>, MockAudio, FakeClock> {
    let key = synchronize(port, wire, candidate());
    Session::open_driver(
        port,
        candidate(),
        &key,
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap()
}

#[derive(Default)]
struct PlatformKeys(Cell<usize>);

impl KeyPort for PlatformKeys {
    fn unlock(&self, server: NonZeroU64, identity: NonZeroU64) -> Result<NonZeroU64, Error> {
        assert_eq!(
            (server, identity),
            (candidate().server, candidate().identity)
        );
        self.0.set(self.0.get() + 1);
        Ok(identity)
    }
}

#[test]
fn changed_peer_closes_store_backed_reconnect_and_clears_rooms() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let first = candidate();
    let scope = Scope::new(first.server, first.identity);
    let pin = PeerFingerprint::new([1; 32]);
    let platform = PlatformKeys::default();
    let mut store = Store::default();
    store
        .register_profile(first.identity, first.identity)
        .unwrap();
    store
        .confirm_peer(store.prepare_peer(scope, pin).unwrap())
        .unwrap();
    store.unlock_profile(scope, Some(pin), &platform).unwrap();

    let setup = |context| {
        let mut driver = port.borrow_mut();
        let keys = store.connection_keys(verify(&mut driver, context), &platform);
        driver.authenticate(context, &keys).unwrap();
        finish_setup(&mut driver, &wire, context);
        keys
    };
    let session = Session::open_driver(
        &port,
        first,
        &setup(first),
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let lose = |sequence| {
        wire.queued.set(Some(Frame {
            context: session.snapshot().context,
            sequence,
            incoming: Incoming::Update(Update::Lost),
        }));
        let Some((scope, Event::Update(seq, Update::Lost))) = port.borrow_mut().poll() else {
            panic!("missing link failure");
        };
        assert_eq!(seq, sequence);
        session.update(scope, sequence, Update::Lost).unwrap();
        assert_eq!(session.snapshot().view.phase, SessionPhase::Reconnecting);
    };
    lose(3);
    let matching = Context::new(first.server, first.identity, id(4));
    session
        .reconnect_driver(&port, matching, &setup(matching))
        .unwrap();
    let old = session.snapshot().context;
    assert_eq!(wire.registration.get(), Some(old));
    assert_eq!(old.epoch, matching.epoch);
    assert_ne!(old, matching);
    assert_eq!(session.snapshot().view.phase, SessionPhase::Ready);

    let room = Room {
        id: id(4),
        parent: None,
        locked: false,
        visible: Some(1),
    };
    session.replace_tree(old, 3, &[room]).unwrap();
    let populated = session.snapshot().cursor();
    assert_eq!(session.tree(populated).unwrap(), [room]);
    lose(4);
    assert!(session
        .tree(session.snapshot().cursor())
        .unwrap()
        .is_empty());

    assert_eq!(platform.0.get(), 5); // Profile unlock and two lookups per successful setup.
    assert!(wire.setup.take().is_some());
    wire.fingerprint.set(Some(PeerFingerprint::new([2; 32])));
    let changed = Context::new(first.server, first.identity, id(5));
    let changed_keys = store.connection_keys(verify(&mut port.borrow_mut(), changed), &platform);
    assert_eq!(
        port.borrow_mut().authenticate(changed, &changed_keys),
        Err(Failure::TrustChanged)
    );
    assert_eq!(
        session.reconnect_driver(&port, changed, &changed_keys),
        Err(Error::Closed)
    );

    let closed = session.snapshot();
    assert_eq!(closed.view.phase, SessionPhase::Closed);
    assert_eq!(closed.context, old);
    assert_eq!(session.tree(populated), Err(Error::Stale));
    assert!(session.tree(closed.cursor()).unwrap().is_empty());

    wire.fingerprint.set(None);
    let retry = Context::new(first.server, first.identity, id(6));
    assert_eq!(
        port.borrow_mut().start(retry, None),
        Err(Failure::TrustChanged)
    );
    assert_eq!(
        session.reconnect_driver(&port, retry, &changed_keys),
        Err(Error::Closed)
    );
    assert_eq!(session.snapshot(), closed);
    assert_eq!(platform.0.get(), 5);
    assert!(wire.setup.get().is_none());
    assert_eq!(wire.registration.get(), Some(old));
}

#[test]
fn cancelled_setup_cannot_publish_and_a_late_cancel_cannot_close_a_session() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let first = candidate();
    let key = synchronize(&port, &wire, first);
    let poll_borrow = port.borrow_mut();
    assert!(matches!(
        Session::open_driver(
            &port,
            first,
            &key,
            MockAudio::default(),
            FakeClock::default()
        ),
        Err(Error::Busy)
    ));
    drop(poll_borrow);
    assert_eq!(port.borrow_mut().cancel_setup(first), Ok(Phase::Closing));
    assert!(matches!(
        Session::open_driver(
            &port,
            first,
            &key,
            MockAudio::default(),
            FakeClock::default()
        ),
        Err(Error::NotReady)
    ));
    assert_eq!(wire.registration.get(), None);
    assert!(port.borrow_mut().poll().is_none());
    assert_eq!(port.borrow().phase(), Phase::Closed);

    let second = Context::new(first.server, first.identity, id(first.epoch.get() + 1));
    let key = synchronize(&port, &wire, second);
    let session = Session::open_driver(
        &port,
        second,
        &key,
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let issued = session.snapshot().context;
    for stale in [first, second, issued] {
        assert_eq!(port.borrow_mut().cancel_setup(stale), Err(Failure::Stale));
    }
    assert_eq!(port.borrow().phase(), Phase::Ready);
    session.submit(send(issued, 1)).unwrap();
    assert_eq!(wire.sent.take(), Some(send(issued, 1)));
    ready(session.close());
    assert!(port.borrow_mut().poll().is_none());
    assert_eq!(port.borrow().phase(), Phase::Closed);
}

#[test]
fn named_tree_reads_the_confirmed_welcome_and_expires_on_change() {
    let wire = Wire::default();
    let context = candidate();
    let mut driver = Driver::new(&wire, FakeClock::default());
    let key = authenticate(&mut driver, context);
    let token = wire.setup.get().unwrap();
    let mut welcome = Welcome::new(token);
    let init = welcome.receive(token, b"initserver aclid=7").unwrap();
    wire.queued.set(Some(Frame {
        context,
        sequence: 1,
        incoming: init.incoming().unwrap(),
    }));
    assert!(matches!(driver.poll(), Some((scope, Event::Admitted)) if scope == context));
    for command in [
        r"channellist cid=23 cpid=9 channel_order=0 channel_name=Night\sShift channel_flag_password=1",
        "notifycliententerview clid=7 ctid=23",
        "channellist cid=9 cpid=0 channel_order=0 channel_name=Games channel_flag_password=0",
    ] {
        assert_eq!(
            welcome
                .receive(token, command.as_bytes())
                .unwrap()
                .incoming(),
            None
        );
    }
    let complete = welcome.receive(token, b"channellistfinished").unwrap();
    wire.queued.set(Some(Frame {
        context,
        sequence: 2,
        incoming: complete.incoming().unwrap(),
    }));
    assert!(
        matches!(driver.poll(), Some((scope, Event::Ready(channel))) if scope == context && channel == id(23))
    );

    let port = RefCell::new(driver);
    let permissions = Permissions {
        talk: Capability::Available(Evidence::Synthetic),
        ..Permissions::default()
    };
    let first = Update::Permissions(id(23), permissions);
    wire.first_bound_update.set(Some((3, first)));
    let session = Session::open(
        Driver::ready(
            &port,
            context,
            &key,
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap(),
    );
    let initial = session.snapshot();
    assert_eq!(initial.view.channel, Some(id(23)));
    assert_eq!(initial.view.permissions, Permissions::default());
    let cursor = initial.cursor();
    let rooms = [
        Room {
            id: id(9),
            parent: None,
            locked: false,
            visible: None,
        },
        Room {
            id: id(23),
            parent: Some(id(9)),
            locked: true,
            visible: None,
        },
    ];
    let rows = session.named_tree(cursor).unwrap();
    assert_eq!(session.tree(cursor).unwrap(), rooms);
    assert_eq!(rows.iter().map(|row| row.room).collect::<Vec<_>>(), rooms);
    let expected_names = [Some("Games"), Some("Night Shift")];
    for (row, name) in rows.iter().zip(expected_names) {
        assert_eq!(row.name.as_deref(), name);
    }
    let debug = format!("{rows:?}\n{rows:#?}");
    assert!(!debug.contains("Games") && !debug.contains("Night Shift"));

    let foreign = fixture().snapshot().cursor();
    assert_eq!(foreign.context.epoch, cursor.context.epoch);
    assert_eq!(foreign.revision, cursor.revision);
    assert_eq!(session.named_tree(foreign), Err(Error::Stale));
    assert_eq!(
        session.named_tree(Cursor {
            schema: cursor.schema + 1,
            ..cursor
        }),
        Err(Error::Stale)
    );
    let issued = wire.registration.get().unwrap();
    assert_eq!(issued, initial.context);
    assert_eq!(session.update(issued, 2, first), Err(Error::Duplicate));
    let Some((scope, Event::Update(sequence, update))) = port.borrow_mut().poll() else {
        panic!("missing first bound update");
    };
    assert_eq!((scope, sequence, update), (issued, 3, first));
    session.update(scope, sequence, update).unwrap();
    let after = session.snapshot();
    assert_eq!(after.view.permissions, permissions);
    assert_eq!(after.tree_revision, initial.tree_revision);
    assert_eq!(session.named_tree(cursor), Err(Error::Stale));
    assert_eq!(session.named_tree(after.cursor()).unwrap(), rows);

    // An accepted metadata-only replacement clears names even for reused IDs.
    session.replace_tree(issued, 4, &rooms).unwrap();
    let replaced = session.snapshot().cursor();
    assert_eq!(session.named_tree(after.cursor()), Err(Error::Stale));
    let unnamed = session.named_tree(replaced).unwrap();
    assert_eq!(
        unnamed.iter().map(|row| row.room).collect::<Vec<_>>(),
        rooms
    );
    assert!(unnamed.iter().all(|row| row.name.is_none()));
    let closed = ready(session.close()).cursor();
    assert_eq!(session.named_tree(replaced), Err(Error::Stale));
    assert!(session.named_tree(closed).unwrap().is_empty());
    drop(session);
    assert_eq!(rows[1].name.as_deref(), Some("Night Shift"));
}

#[test]
fn reconnect_binds_only_the_original_driver_and_preserves_callback_origins() {
    let wire = Wire::default();
    let other_wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let other_port = RefCell::new(Driver::new(&other_wire, FakeClock::default()));
    let session = open(&port, &wire);
    let other = open(&other_port, &other_wire);
    let old = wire.registration.get().unwrap();
    let foreign = other_wire.registration.get().unwrap();
    assert_ne!(old, foreign);
    assert_eq!(old, session.snapshot().context);
    assert_eq!(old.epoch, foreign.epoch);
    let failed = Context::new(old.server, old.identity, id(4));
    for (driver, backend, owner) in [(&port, &wire, &session), (&other_port, &other_wire, &other)] {
        let context = backend.registration.get().unwrap();
        owner.submit(send(context, 1)).unwrap();
        assert_eq!(backend.sent.take(), Some(send(context, 1)));
        backend.queued.set(Some(Frame {
            context,
            sequence: 3,
            incoming: Incoming::Update(Update::Lost),
        }));
        let Some((scope, Event::Update(seq, update))) = driver.borrow_mut().poll() else {
            panic!("missing link failure");
        };
        owner.update(scope, seq, update).unwrap();
    }
    let mut locked = synchronize(&port, &wire, failed);
    let other_keys = synchronize(&other_port, &other_wire, failed);
    assert_eq!(
        session.reconnect_driver(&other_port, failed, &other_keys),
        Err(Error::Stale)
    );
    assert_eq!(other_port.borrow().phase(), Phase::AwaitingControl);
    assert_eq!(other_wire.registration.get(), None);
    other
        .reconnect_driver(&other_port, failed, &other_keys)
        .unwrap();
    locked.local.locked = true;
    assert_eq!(
        session.reconnect_driver(&port, failed, &locked),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(session.snapshot().context, old);
    assert_eq!(wire.registration.get(), None);
    assert_eq!(port.borrow().phase(), Phase::Closing);
    assert!(port.borrow_mut().poll().is_none());

    let next = Context::new(old.server, old.identity, id(5));
    let fresh = synchronize(&port, &wire, next);
    let borrowed = port.borrow();
    assert_eq!(
        session.reconnect_driver(&port, next, &fresh),
        Err(Error::Busy)
    );
    drop(borrowed);
    // A second initial open must never consume a reconnect or its keys.
    assert!(matches!(
        Session::open_driver(
            &port,
            next,
            &fresh,
            MockAudio::default(),
            FakeClock::default()
        ),
        Err(Error::Stale)
    ));
    assert_eq!(port.borrow().phase(), Phase::AwaitingControl);
    assert_eq!(wire.registration.get(), None);
    session.reconnect_driver(&port, next, &fresh).unwrap();
    let issued = wire.registration.get().unwrap();
    assert_eq!(issued, session.snapshot().context);
    assert_ne!(issued, next);
    let message = send(issued, 1);
    session.submit(message).unwrap();
    assert_eq!(wire.sent.take(), Some(message));
    let ack = Update::Ack(message.id, true);
    for context in [old, foreign, next] {
        wire.queued.set(Some(Frame {
            context,
            sequence: 99,
            incoming: Incoming::Update(ack),
        }));
        assert!(port.borrow_mut().poll().is_none());
        assert_eq!(session.update(context, 99, ack), Err(Error::Stale));
    }
    wire.queued.set(Some(Frame {
        context: issued,
        sequence: 3,
        incoming: Incoming::Update(ack),
    }));
    let Some((scope, Event::Update(seq, update))) = port.borrow_mut().poll() else {
        panic!("missing acknowledgement");
    };
    session.update(scope, seq, update).unwrap();
    let receipts = session.recover().terminal_receipts;
    assert_eq!(receipts[0].command.context, old);
    assert_eq!(receipts[0].outcome, Outcome::Uncertain);
    assert_eq!(receipts[1].command, message);
    assert_eq!(receipts[1].outcome, Outcome::Accepted);
    ready(session.close());
    assert_eq!(port.borrow().phase(), Phase::Closing);
    assert_eq!(other_port.borrow().phase(), Phase::Ready);
}
