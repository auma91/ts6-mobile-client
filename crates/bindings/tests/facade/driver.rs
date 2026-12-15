use super::{candidate, id, keys, ready, send};
use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::num::NonZeroU64;
use std::task::Poll;
use ts6_bindings::{Command, Context, Error, Session, Update};
use ts6_session::control::Outcome;
use ts6_session::ports::mock::{FakeClock, MockAudio};
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Backend, Driver, Event, Failure, FailureOrigin, Frame, Incoming,
    Phase, SetupToken,
};

#[derive(Default)]
struct Wire {
    registration: Cell<Option<Context>>,
    queued: Cell<Option<Frame>>,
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
        }))
    }

    fn authenticate(
        &mut self,
        epoch: &mut NonZeroU64,
        context: Context,
        _: SetupToken,
    ) -> Result<(), Failure> {
        assert_eq!(*epoch, context.epoch);
        self.registration.set(None);
        Ok(())
    }

    fn bind_context(&mut self, epoch: &mut NonZeroU64, issued: Context) {
        assert_eq!(*epoch, issued.epoch);
        assert_eq!(self.registration.replace(Some(issued)), None);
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

fn synchronize(port: &Port<'_>, wire: &Wire, context: Context) {
    let mut driver = port.borrow_mut();
    driver.start(context, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(context, address()).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    driver.authenticate(context).unwrap();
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

fn open<'a, 'b>(port: &'a Port<'b>, wire: &Wire) -> Session<&'a Port<'b>, MockAudio, FakeClock> {
    synchronize(port, wire, candidate());
    Session::open(
        Driver::ready(
            port,
            candidate(),
            &keys(candidate()),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap(),
    )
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
        synchronize(driver, backend, failed);
    }
    assert_eq!(
        session.reconnect_driver(&other_port, failed, &keys(failed)),
        Err(Error::Stale)
    );
    assert_eq!(other_port.borrow().phase(), Phase::AwaitingControl);
    assert_eq!(other_wire.registration.get(), None);
    other
        .reconnect_driver(&other_port, failed, &keys(failed))
        .unwrap();
    let mut locked = keys(failed);
    locked.locked = true;
    assert_eq!(
        session.reconnect_driver(&port, failed, &locked),
        Err(Error::KeyUnavailable)
    );
    assert_eq!(session.snapshot().context, old);
    assert_eq!(wire.registration.get(), None);
    assert_eq!(port.borrow().phase(), Phase::Closing);
    assert!(port.borrow_mut().poll().is_none());

    let next = Context::new(old.server, old.identity, id(5));
    synchronize(&port, &wire, next);
    session.reconnect_driver(&port, next, &keys(next)).unwrap();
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
