use std::net::SocketAddr;
use std::task::Poll;

use ts6_session::control::{Command, Context, Phase, View};
use ts6_session::ports::mock::{FakeClock, MockAudio};
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, FailureOrigin, Frame,
    Incoming,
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

fn pinned_owner() -> (CheckpointOwner<MemoryPort>, MemoryPort) {
    let port = seeded_port();
    let mut owner = CheckpointOwner::open(port.clone()).unwrap();
    set_pin(&mut owner, scope(), pin());
    owner.checkpoint().unwrap();
    port.0.borrow_mut().unlock_result = Some((scope(), Ok(id(3))));
    (owner, port)
}

fn verified(wire: &Wire, candidate: Context) -> (Driver<&Wire, FakeClock>, VerifiedPeer) {
    let mut driver = Driver::new(wire, FakeClock::default());
    driver.start(candidate, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(candidate, endpoint()).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    let evidence = driver.take_verified_peer(candidate).unwrap();
    (driver, evidence)
}

fn synchronized(mut driver: Driver<&Wire, FakeClock>) -> RefCell<Driver<&Wire, FakeClock>> {
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(_)))));
    RefCell::new(driver)
}

fn admit(
    driver: &RefCell<Driver<&Wire, FakeClock>>,
    login: &mut CheckpointLogin<'_, MemoryPort>,
) -> Result<View, KeyError> {
    login
        .ready(driver, MockAudio::default(), FakeClock::default())
        .map(|control| control.snapshot().view)
}

#[test]
fn a_competing_pin_publication_is_blocked_through_authentication_and_admission() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let mut writer = CheckpointOwner::open(port.clone()).unwrap();
    set_pin(&mut writer, scope(), PeerFingerprint::new([8; 32]));
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let first = Wire {
        contender: Some(RefCell::new(writer)),
        ..wire(pin())
    };
    let second = wire(pin());
    let (mut driver, evidence) = verified(&first, candidate);
    let (mut foreign, _) = verified(&second, candidate);
    let mut login = owner.connection_login(evidence);
    assert_eq!(login.authenticate(&mut foreign), Err(Failure::Stale));
    assert_eq!(second.authentications.get(), 0);
    assert_eq!(port.0.borrow().lookups.get(), 1);

    login.authenticate(&mut driver).unwrap();
    assert_eq!(login.authenticate(&mut driver), Err(Failure::InvalidState));
    assert_eq!(first.authentications.get(), 1);
    assert_eq!(port.0.borrow().lookups.get(), 2);
    let driver = synchronized(driver);
    let view = admit(&driver, &mut login).unwrap();
    assert_eq!(view.phase, Phase::Ready);
    assert!(!view.microphone_open);
    assert_eq!(port.0.borrow().lookups.get(), 3);
    assert_eq!(
        first.contender.as_ref().unwrap().borrow_mut().checkpoint(),
        Ok(id(3))
    );
}

#[test]
fn newer_checkpoint_refuses_authentication_or_admission_before_lookup() {
    for stage in [KeyUse::Authentication, KeyUse::Admission] {
        let (mut owner, port) = pinned_owner();
        owner.unlock_profile(scope(), pin()).unwrap();
        let mut writer = CheckpointOwner::open(port.clone()).unwrap();
        let candidate = Context::new(scope().server, scope().identity, id(1));
        let wire = wire(pin());
        let (mut driver, evidence) = verified(&wire, candidate);
        let mut login = owner.connection_login(evidence);

        if stage == KeyUse::Authentication {
            writer.checkpoint().unwrap();
            assert_eq!(
                login.authenticate(&mut driver),
                Err(Failure::Authentication)
            );
            assert_eq!(wire.authentications.get(), 0);
            assert_eq!(port.0.borrow().lookups.get(), 1);
        } else {
            login.authenticate(&mut driver).unwrap();
            let driver = synchronized(driver);
            writer.checkpoint().unwrap();
            assert_eq!(
                admit(&driver, &mut login).err(),
                Some(KeyError::KeyUnavailable)
            );
            assert_eq!(port.0.borrow().lookups.get(), 2);
        }

        assert_eq!(owner.checkpoint(), Err(Retired));
    }
}

#[test]
fn staged_pin_change_refuses_both_the_old_and_uncommitted_peer() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let replacement = PeerFingerprint::new([8; 32]);
    set_pin(&mut owner, scope(), replacement);

    let candidate = Context::new(scope().server, scope().identity, id(1));
    for (fingerprint, reason) in [
        (pin(), Failure::TrustChanged),
        (replacement, Failure::Authentication),
    ] {
        let wire = wire(fingerprint);
        let (mut driver, evidence) = verified(&wire, candidate);
        let mut login = owner.connection_login(evidence);
        assert_eq!(login.authenticate(&mut driver), Err(reason));
        assert_eq!(wire.authentications.get(), 0);
        assert_eq!(port.0.borrow().lookups.get(), 1);
    }
    assert!(owner.edit_metadata().is_ok());
}

#[test]
fn unlocking_one_profile_leaves_the_other_locked() {
    let (mut owner, port) = pinned_owner();
    let other = Scope::new(scope().server, id(6));
    owner
        .edit_metadata()
        .unwrap()
        .register_profile(other.identity, id(7))
        .unwrap();
    port.0.borrow_mut().inventory.push((other.identity, id(7)));
    set_pin(&mut owner, other, pin());
    owner.checkpoint().unwrap();
    owner.unlock_profile(scope(), pin()).unwrap();

    let candidate = Context::new(other.server, other.identity, id(1));
    let wire = wire(pin());
    let (mut driver, evidence) = verified(&wire, candidate);
    let mut login = owner.connection_login(evidence);
    assert_eq!(
        login.authenticate(&mut driver),
        Err(Failure::Authentication)
    );
    assert_eq!(wire.authentications.get(), 0);
    assert_eq!(port.0.borrow().lookups.get(), 1);
}

#[test]
fn admission_refuses_a_changed_registration_before_lookup() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let wire = wire(pin());
    let (mut driver, evidence) = verified(&wire, candidate);
    let mut login = owner.connection_login(evidence);
    login.authenticate(&mut driver).unwrap();
    let driver = synchronized(driver);

    port.0.borrow_mut().inventory[0].1 = id(4);
    assert_eq!(
        admit(&driver, &mut login).err(),
        Some(KeyError::KeyUnavailable)
    );
    assert_eq!(port.0.borrow().lookups.get(), 2);
    assert_eq!(owner.checkpoint(), Err(Retired));
}
