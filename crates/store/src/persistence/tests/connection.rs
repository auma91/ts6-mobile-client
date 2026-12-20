use std::net::SocketAddr;
use std::task::Poll;

use ts6_session::control::{Command, Context};
use ts6_session::ports::{mock::FakeClock, KeyPort};
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
    Frame, Incoming, KeyRequest, KeyUse, Phase as DriverPhase, SetupToken, VerifiedPeer,
};

use super::*;

struct Wire {
    peer: PeerFingerprint,
    authentications: Cell<usize>,
    contender: Option<RefCell<CheckpointOwner<MemoryPort>>>,
}

impl Wire {
    fn assert_checkpoint_held(&self) {
        if let Some(writer) = &self.contender {
            assert_eq!(
                writer.borrow_mut().checkpoint(),
                Err(Reserve(ReserveError::Unavailable))
            );
        }
    }
}

struct Connection {
    epoch: NonZeroU64,
    context: Option<Context>,
    sequence: u64,
}

fn endpoint() -> SocketAddr {
    ([192, 0, 2, 1], 9987).into()
}

impl Backend for &Wire {
    type Resolution = Attempt;
    type Connection = Connection;
    type Request = ();

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(
        &mut self,
        attempt: &mut Attempt,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*attempt, endpoint())))
    }

    fn acquire(&mut self, epoch: NonZeroU64, _: SocketAddr) -> Result<Connection, Failure> {
        Ok(Connection {
            epoch,
            context: None,
            sequence: 0,
        })
    }

    fn poll_peer(
        &mut self,
        connection: &mut Connection,
    ) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: connection.epoch,
            server: scope().server,
            endpoint: endpoint(),
            fingerprint: self.peer,
        }))
    }

    fn authenticate(
        &mut self,
        connection: &mut Connection,
        authentication: &Authentication,
    ) -> Result<(), Failure> {
        self.assert_checkpoint_held();
        assert_eq!(authentication.handle(), id(3));
        self.authentications.set(self.authentications.get() + 1);
        connection.context = Some(authentication.context());
        Ok(())
    }

    fn bind_context(&mut self, connection: &mut Connection, issued: Context) {
        self.assert_checkpoint_held();
        connection.context = Some(issued);
    }

    fn poll_frame(
        &mut self,
        connection: &mut Connection,
    ) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        let incoming = match connection.sequence {
            0 => Incoming::Admitted,
            1 => Incoming::Synchronized(id(5)),
            _ => return Poll::Pending,
        };
        connection.sequence += 1;
        Poll::Ready(Ok(Frame {
            context: connection.context.unwrap(),
            sequence: connection.sequence,
            incoming,
        }))
    }

    fn send(&mut self, _: &mut Connection, _: Command) -> Result<(), KeyError> {
        panic!("unexpected send")
    }

    fn quit(&mut self, _: &mut Connection, _: u64) -> Result<(), Failure> {
        Ok(())
    }

    fn poll_quit(&mut self, _: &mut Connection) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

fn scope() -> Scope {
    Scope::new(id(1), id(2))
}

fn pin() -> PeerFingerprint {
    PeerFingerprint::new([7; 32])
}

fn wire(peer: PeerFingerprint) -> Wire {
    Wire {
        peer,
        authentications: Cell::new(0),
        contender: None,
    }
}

fn verified(wire: &Wire, candidate: Context) -> (Driver<&Wire, FakeClock>, VerifiedPeer) {
    let mut driver = Driver::new(wire, FakeClock::default());
    let evidence = verify(&mut driver, candidate);
    (driver, evidence)
}

fn verify(driver: &mut Driver<&Wire, FakeClock>, candidate: Context) -> VerifiedPeer {
    driver.start(candidate, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(candidate, endpoint()).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    driver.take_verified_peer(candidate).unwrap()
}

fn synchronized(mut driver: Driver<&Wire, FakeClock>) -> RefCell<Driver<&Wire, FakeClock>> {
    synchronize(&mut driver);
    RefCell::new(driver)
}

fn synchronize(driver: &mut Driver<&Wire, FakeClock>) {
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(_)))));
}

struct ExternalKeys<'a>(&'a VerifiedPeer);

impl KeyPort for ExternalKeys<'_> {
    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, KeyError> {
        Err(KeyError::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        self.0.matches(token).then_some(()).ok_or(Failure::Stale)
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, KeyError> {
        (request.purpose() == KeyUse::Authentication && request.matches(self.0))
            .then_some(id(3))
            .ok_or(KeyError::Unverified)
    }
}

#[test]
fn equal_numeric_candidates_keep_distinct_setup_owners() {
    let wire = wire(pin());
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let (mut first, peer) = verified(&wire, candidate);
    let (other, foreign) = verified(&wire, candidate);
    assert!(first.matches_verified_peer(&peer));
    assert!(!other.matches_verified_peer(&peer));
    first.authenticate(candidate, &ExternalKeys(&peer)).unwrap();
    let first = synchronized(first);
    assert!(first.borrow().matches_verified_peer(&peer));
    assert!(!first.borrow().matches_verified_peer(&foreign));
    assert_eq!(first.borrow().phase(), DriverPhase::AwaitingControl);
    assert_eq!(other.phase(), DriverPhase::Verified);
}
