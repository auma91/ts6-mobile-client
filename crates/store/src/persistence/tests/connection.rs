use std::net::SocketAddr;
use std::task::Poll;

use ts6_session::control::{
    Capability, Command, Context, Evidence, Intent, Permissions, Phase, Update, View, SCHEMA,
};
use ts6_session::ports::mock::{FakeClock, MockAudio};
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, FailureOrigin, Frame,
    Incoming, Phase as DriverPhase,
};

use super::*;

struct Wire {
    peer: PeerFingerprint,
    authentications: Cell<usize>,
    quits: Cell<usize>,
    channel: Cell<NonZeroU64>,
    update: Cell<Option<Update>>,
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
            1 => Incoming::Synchronized(self.channel.get()),
            _ => match self.update.take() {
                Some(update) => Incoming::Update(update),
                None => return Poll::Pending,
            },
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
        self.quits.set(self.quits.get() + 1);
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
        quits: Cell::new(0),
        channel: Cell::new(id(5)),
        update: Cell::new(None),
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
    let evidence = verify(&mut driver, candidate);
    (driver, evidence)
}

fn verify(driver: &mut Driver<&Wire, impl Clock>, candidate: Context) -> VerifiedPeer {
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

fn deliver_update(
    wire: &Wire,
    driver: &RefCell<Driver<&Wire, FakeClock>>,
    control: &mut Control<&RefCell<Driver<&Wire, FakeClock>>, MockAudio, FakeClock>,
    update: Update,
) {
    assert_eq!(wire.update.replace(Some(update)), None);
    let Some((context, Event::Update(sequence, observed))) = driver.borrow_mut().poll() else {
        panic!();
    };
    assert_eq!(observed, update);
    control.update(context, sequence, observed).unwrap();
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

fn admit(
    driver: &RefCell<Driver<&Wire, FakeClock>>,
    login: &mut CheckpointLogin<'_, MemoryPort>,
) -> Result<View, KeyError> {
    login
        .ready(driver, MockAudio::default(), FakeClock::default())
        .map(|control| control.snapshot().view)
}

#[test]
fn login_stop_cancels_only_its_verified_driver() {
    let (mut owner, port) = pinned_owner();
    let wire = wire(pin());
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, candidate);
    let (mut foreign, _) = verified(&wire, candidate);
    let login = owner.connection_login(peer);
    // Holding native state exclusively makes any checkpoint access fail the test.
    let _native_state = port.0.borrow_mut();

    assert_eq!(login.cancel_setup(&mut foreign), Err(Failure::Stale));
    assert_eq!(foreign.phase(), DriverPhase::Verified);
    assert_eq!(login.cancel_setup(&mut driver), Ok(DriverPhase::Closed));
    assert!(driver.poll().is_none());
    assert_eq!(wire.authentications.get(), 0);
    assert_eq!(wire.quits.get(), 0);
}

#[test]
fn login_stop_after_authentication_leaves_quit_to_the_driver_owner() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, candidate);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver).unwrap();
    assert_eq!(driver.phase(), DriverPhase::Authenticating);
    let _native_state = port.0.borrow_mut();

    // The admission frame is already queued when Stop begins teardown.
    assert_eq!(login.cancel_setup(&mut driver), Ok(DriverPhase::Closing));
    assert_eq!(login.cancel_setup(&mut driver), Ok(DriverPhase::Closing));
    assert_eq!(wire.quits.get(), 1);
    assert!(driver.poll().is_none());
    assert_eq!(driver.phase(), DriverPhase::Closed);
    assert_eq!(wire.authentications.get(), 1);
}

#[test]
fn late_login_stop_leaves_the_published_session_ready_and_muted() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, candidate);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver).unwrap();
    let driver = synchronized(driver);
    let control = login
        .ready(&driver, MockAudio::default(), FakeClock::default())
        .unwrap();
    let published = control.snapshot();
    let _native_state = port.0.borrow_mut();

    assert_eq!(
        login.cancel_setup(&mut driver.borrow_mut()),
        Err(Failure::Stale)
    );
    assert_eq!(driver.borrow().phase(), DriverPhase::Ready);
    assert_eq!(control.snapshot(), published);
    assert_eq!(published.view.phase, Phase::Ready);
    assert!(!published.view.microphone_open);
    assert_eq!(wire.quits.get(), 0);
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
fn login_cannot_expire_a_foreign_driver_with_the_same_context() {
    struct SetupClock<'a>(&'a Cell<u64>);
    impl Clock for SetupClock<'_> {
        fn now_ms(&self) -> u64 {
            self.0.get()
        }
    }

    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, candidate);
    let now = Cell::new(0);
    let mut foreign = Driver::new(&wire, SetupClock(&now));
    let foreign_peer = verify(&mut foreign, candidate);
    now.set(ts6_session::transport::SETUP_TIMEOUT_MS);

    let mut login = owner.connection_login(peer);
    assert_eq!(login.authenticate(&mut foreign), Err(Failure::Stale));
    assert_eq!(foreign.phase(), DriverPhase::Verified);
    assert_eq!(port.0.borrow().lookups.get(), 1);
    login.authenticate(&mut driver).unwrap();
    assert_eq!(wire.authentications.get(), 1);

    let mut own_login = owner.connection_login(foreign_peer);
    assert_eq!(own_login.authenticate(&mut foreign), Err(Failure::Timeout));
    assert_eq!(foreign.phase(), DriverPhase::Closed);
    assert_eq!(port.0.borrow().lookups.get(), 2);
}

#[test]
fn ready_rejects_external_authentication_and_leaves_a_matching_candidate_untouched() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let candidate = Context::new(scope().server, scope().identity, id(1));
    let (mut foreign, foreign_peer) = verified(&wire, candidate);
    foreign
        .authenticate(candidate, &ExternalKeys(&foreign_peer))
        .unwrap();
    let foreign = synchronized(foreign);
    {
        let mut login = owner.connection_login(foreign_peer);
        assert_eq!(
            admit(&foreign, &mut login).err(),
            Some(KeyError::Unverified)
        );
        assert_eq!(foreign.borrow().phase(), DriverPhase::AwaitingControl);
        assert_eq!(port.0.borrow().lookups.get(), 1);
    }

    let (mut driver, peer) = verified(&wire, candidate);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver).unwrap();
    let driver = synchronized(driver);
    assert_eq!(admit(&foreign, &mut login).err(), Some(KeyError::Stale));
    assert_eq!(foreign.borrow().phase(), DriverPhase::AwaitingControl);
    assert_eq!(port.0.borrow().lookups.get(), 2);
    assert_eq!(admit(&driver, &mut login).unwrap().phase, Phase::Ready);
    assert_eq!(port.0.borrow().lookups.get(), 3);
}

#[test]
fn reconnect_rejects_external_authentication_and_a_login_for_another_driver() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let initial = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, initial);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver).unwrap();
    let driver = synchronized(driver);
    let mut control = login
        .ready(&driver, MockAudio::default(), FakeClock::default())
        .unwrap();
    let old = control.snapshot().context;
    control.update(old, 1, Update::Lost).unwrap();
    assert!(driver.borrow_mut().poll().is_none());
    let reconnecting = control.snapshot();
    assert_eq!(reconnecting.view.phase, Phase::Reconnecting);

    let candidate = Context::new(scope().server, scope().identity, id(2));
    let peer = {
        let mut driver = driver.borrow_mut();
        let peer = verify(&mut driver, candidate);
        driver
            .authenticate(candidate, &ExternalKeys(&peer))
            .unwrap();
        synchronize(&mut driver);
        peer
    };
    {
        let mut login = owner.connection_login(peer);
        assert_eq!(
            login.reconnect(&driver, &mut control),
            Err(KeyError::Unverified)
        );
        assert_eq!(driver.borrow().phase(), DriverPhase::AwaitingControl);
        assert_eq!(control.snapshot(), reconnecting);
        assert_eq!(port.0.borrow().lookups.get(), 3);
    }

    let (mut foreign, peer) = verified(&wire, candidate);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut foreign).unwrap();
    let _foreign = synchronized(foreign);
    assert_eq!(login.reconnect(&driver, &mut control), Err(KeyError::Stale));
    assert_eq!(driver.borrow().phase(), DriverPhase::AwaitingControl);
    assert_eq!(control.snapshot(), reconnecting);
    assert_eq!(port.0.borrow().lookups.get(), 4);
}

#[test]
fn reconnect_replaces_the_lost_context_and_ignores_late_stop() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let initial = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, initial);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver).unwrap();
    let driver = synchronized(driver);
    let mut control = login
        .ready(&driver, MockAudio::default(), FakeClock::default())
        .unwrap();
    let old = control.snapshot().context;
    control.update(old, 1, Update::MicPermission(true)).unwrap();
    let permissions = Permissions {
        talk: Capability::Available(Evidence::Synthetic),
        ..Permissions::default()
    };
    deliver_update(
        &wire,
        &driver,
        &mut control,
        Update::Permissions(id(5), permissions),
    );
    let press = Command {
        schema: SCHEMA,
        context: old,
        id: id(1),
        intent: Intent::Press(control.snapshot().view.capture_generation),
    };
    control.submit(press).unwrap();
    assert!(control.snapshot().view.microphone_open);

    deliver_update(&wire, &driver, &mut control, Update::Lost);
    let lost = control.snapshot();
    assert_eq!(lost.context, old);
    assert_eq!(lost.view.phase, Phase::Reconnecting);
    assert!(!lost.view.microphone_open);
    assert_eq!(driver.borrow().phase(), DriverPhase::Closed);

    wire.channel.set(id(6));
    let candidate = Context::new(old.server, old.identity, id(2));
    let peer = verify(&mut driver.borrow_mut(), candidate);
    assert_eq!(
        login.cancel_setup(&mut driver.borrow_mut()),
        Err(Failure::Stale)
    );
    assert_eq!(driver.borrow().phase(), DriverPhase::Verified);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver.borrow_mut()).unwrap();
    synchronize(&mut driver.borrow_mut());
    assert_eq!(port.0.borrow().lookups.get(), 4);
    login.reconnect(&driver, &mut control).unwrap();
    assert_eq!(port.0.borrow().lookups.get(), 5);
    assert_eq!(wire.authentications.get(), 2);

    let rejoined = control.snapshot();
    assert_eq!(rejoined.context.server, candidate.server);
    assert_eq!(rejoined.context.identity, candidate.identity);
    assert_eq!(rejoined.context.epoch, candidate.epoch);
    assert_ne!(rejoined.context, candidate);
    assert_eq!(rejoined.view.phase, Phase::Ready);
    assert_eq!(rejoined.view.channel, Some(id(6)));
    assert!(!rejoined.view.microphone_open);
    assert!(!rejoined.view.mic_allowed);
    assert_eq!(control.submit(press), Err(KeyError::Stale));
    assert_eq!(
        control.update(old, u64::MAX, Update::Lost),
        Err(KeyError::Stale)
    );
    {
        let _native_state = port.0.borrow_mut();
        assert_eq!(
            login.cancel_setup(&mut driver.borrow_mut()),
            Err(Failure::Stale)
        );
    }
    assert_eq!(driver.borrow().phase(), DriverPhase::Ready);
    assert_eq!(control.snapshot(), rejoined);
    assert_eq!(wire.quits.get(), 0);
    deliver_update(
        &wire,
        &driver,
        &mut control,
        Update::Permissions(id(6), permissions),
    );
    assert_eq!(control.snapshot().view.permissions, permissions);
    assert!(!control.snapshot().view.microphone_open);

    control.close();
    assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
    assert_eq!(wire.quits.get(), 1);
    assert!(driver.borrow_mut().poll().is_none());
    assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
}

#[test]
fn reconnect_refuses_a_newly_committed_pin_before_key_lookup() {
    let (mut owner, port) = pinned_owner();
    owner.unlock_profile(scope(), pin()).unwrap();
    let wire = wire(pin());
    let initial = Context::new(scope().server, scope().identity, id(1));
    let (mut driver, peer) = verified(&wire, initial);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver).unwrap();
    let driver = synchronized(driver);
    let mut control = login
        .ready(&driver, MockAudio::default(), FakeClock::default())
        .unwrap();
    deliver_update(&wire, &driver, &mut control, Update::Lost);
    let lost = control.snapshot();
    assert_eq!(lost.view.phase, Phase::Reconnecting);

    let candidate = Context::new(scope().server, scope().identity, id(2));
    let peer = verify(&mut driver.borrow_mut(), candidate);
    let mut login = owner.connection_login(peer);
    login.authenticate(&mut driver.borrow_mut()).unwrap();
    synchronize(&mut driver.borrow_mut());
    assert_eq!(port.0.borrow().lookups.get(), 4);

    let mut writer = CheckpointOwner::open(port.clone()).unwrap();
    set_pin(&mut writer, scope(), PeerFingerprint::new([8; 32]));
    writer.checkpoint().unwrap();

    assert_eq!(
        login.reconnect(&driver, &mut control),
        Err(KeyError::KeyUnavailable)
    );
    assert_eq!(port.0.borrow().lookups.get(), 4);
    assert_eq!(control.snapshot(), lost);
    assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
    assert_eq!(wire.quits.get(), 1);
    assert!(driver.borrow_mut().poll().is_none());
    assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
    assert_eq!(owner.checkpoint(), Err(Retired));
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
