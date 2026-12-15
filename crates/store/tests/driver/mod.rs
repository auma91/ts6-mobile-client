use super::*;
use std::net::SocketAddr;
use std::task::Poll;
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
    Frame, Incoming,
};

mod client_init;

#[derive(Default)]
struct Lab {
    authentications: Cell<usize>,
    handle: Cell<Option<NonZeroU64>>,
    fingerprint: Cell<u8>,
    client_init: Option<client_init::Probe>,
}

fn endpoint() -> SocketAddr {
    ([127, 0, 0, 1], 9987).into()
}

impl Backend for &Lab {
    type Resolution = Attempt;
    type Connection = (NonZeroU64, Option<Context>, u64);
    type Request = ();

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(
        &mut self,
        op: &mut Attempt,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*op, endpoint())))
    }

    fn acquire(&mut self, epoch: NonZeroU64, _: SocketAddr) -> Result<Self::Connection, Failure> {
        Ok((epoch, None, 0))
    }

    fn poll_peer(
        &mut self,
        connection: &mut Self::Connection,
    ) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: connection.0,
            fingerprint: peer(self.fingerprint.get()),
            server: id(1),
            endpoint: endpoint(),
        }))
    }

    fn authenticate(
        &mut self,
        connection: &mut Self::Connection,
        authentication: &Authentication,
    ) -> Result<(), Failure> {
        let context = authentication.context();
        assert_eq!(connection.0, context.epoch);
        if let Some(probe) = &self.client_init {
            probe.encode(authentication)?;
        }
        self.handle.set(Some(authentication.handle()));
        self.authentications.set(self.authentications.get() + 1);
        connection.1 = Some(context);
        Ok(())
    }

    fn bind_context(&mut self, connection: &mut Self::Connection, issued: Context) {
        connection.1 = Some(issued);
    }

    fn poll_frame(
        &mut self,
        connection: &mut Self::Connection,
    ) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        let incoming = match connection.2 {
            0 => Incoming::Admitted,
            1 => Incoming::Synchronized(id(5)),
            _ => return Poll::Pending,
        };
        connection.2 += 1;
        Poll::Ready(Ok(Frame {
            context: connection.1.unwrap(),
            sequence: connection.2,
            incoming,
        }))
    }

    fn send(&mut self, _: &mut Self::Connection, _: Command) -> Result<(), Error> {
        panic!("unexpected send")
    }

    fn quit(&mut self, _: &mut Self::Connection, _: u64) -> Result<(), Failure> {
        Ok(())
    }
    fn poll_quit(&mut self, _: &mut Self::Connection) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

type TestDriver<'a> = Driver<&'a Lab, FixedClock>;

fn verify(driver: &mut TestDriver<'_>, candidate: Context) {
    driver.start(candidate, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(candidate, endpoint()).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
}

fn synchronize(driver: &mut TestDriver<'_>) {
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(_)))));
}

fn unlocked() -> (Store, Keys) {
    let scope = Scope::new(id(1), id(2));
    let platform = Keys::new(id(31));
    let mut store = Store::default();
    store.register_profile(scope.identity, id(31)).unwrap();
    pin(&mut store, scope, peer(1));
    store
        .unlock_profile(scope, Some(peer(1)), &platform)
        .unwrap();
    platform.calls.borrow_mut().clear();
    (store, platform)
}

#[test]
fn equal_candidates_cannot_exchange_connection_trust() {
    let (store, platform) = unlocked();
    let (a, b) = (Lab::default(), Lab::default());
    a.fingerprint.set(1);
    b.fingerprint.set(1);
    let mut first = Driver::new(&a, FixedClock);
    let mut second = Driver::new(&b, FixedClock);
    let candidate = context(1);
    verify(&mut first, candidate);
    verify(&mut second, candidate);
    let keys = store.connection_keys(first.take_verified_peer(candidate).unwrap(), &platform);
    assert!(matches!(
        first.take_verified_peer(candidate),
        Err(Failure::Stale)
    ));
    assert_eq!(
        keys.unlock(candidate.server, candidate.identity),
        Err(Error::Unverified)
    );
    assert_eq!(keys.unlock_for_attempt(candidate), Err(Error::Unverified));
    assert_eq!(second.authenticate(candidate, &keys), Err(Failure::Stale));
    assert_eq!(
        (b.authentications.get(), platform.calls.borrow().len()),
        (0, 0)
    );

    let own = store.connection_keys(second.take_verified_peer(candidate).unwrap(), &platform);
    second.authenticate(candidate, &own).unwrap();
    assert_eq!(b.handle.get(), Some(id(31)));
    assert_eq!(platform.calls.borrow().len(), 1);
    synchronize(&mut second);
    let second = RefCell::new(second);
    let stops = Cell::new(0);
    let rejected = Control::ready(candidate, id(5), &keys, &second, Audio(&stops), FixedClock)
        .err()
        .expect("another driver's evidence cannot authorize Ready");
    assert_eq!(rejected.error, Error::Stale);
    assert_eq!(stops.get(), 1);
    assert_eq!(platform.calls.borrow().len(), 1);

    first.authenticate(candidate, &keys).unwrap();
    assert_eq!(platform.calls.borrow().len(), 2);
    synchronize(&mut first);
    let first = RefCell::new(first);
    let control = Driver::ready(&first, candidate, &keys, Audio(&stops), FixedClock).unwrap();
    assert_eq!(control.snapshot().view.phase, Phase::Ready);
    assert_eq!(platform.calls.borrow().len(), 3);
}

#[test]
fn unused_evidence_from_a_cancelled_attempt_cannot_authorize_a_new_epoch() {
    let (store, platform) = unlocked();
    let lab = Lab::default();
    lab.fingerprint.set(1);
    let mut driver = Driver::new(&lab, FixedClock);
    verify(&mut driver, context(1));
    let stale = store.connection_keys(driver.take_verified_peer(context(1)).unwrap(), &platform);
    ts6_session::ports::Transport::disconnect(&mut driver, context(1));
    verify(&mut driver, context(2));
    assert_eq!(driver.authenticate(context(2), &stale), Err(Failure::Stale));
    assert_eq!(lab.authentications.get(), 0);
    assert!(platform.calls.borrow().is_empty());
    let fresh = store.connection_keys(driver.take_verified_peer(context(2)).unwrap(), &platform);
    driver.authenticate(context(2), &fresh).unwrap();
    assert_eq!(lab.authentications.get(), 1);
}

#[test]
fn changed_pin_retires_reconnecting_owner() {
    let (store, platform) = unlocked();
    let lab = Lab::default();
    lab.fingerprint.set(1);
    let mut driver = Driver::new(&lab, FixedClock);
    verify(&mut driver, context(1));
    let keys = store.connection_keys(driver.take_verified_peer(context(1)).unwrap(), &platform);
    driver.authenticate(context(1), &keys).unwrap();
    synchronize(&mut driver);
    let driver = RefCell::new(driver);
    let stops = Cell::new(0);
    let mut control = Driver::ready(&driver, context(1), &keys, Audio(&stops), FixedClock).unwrap();
    let old = control.snapshot().context;
    control.update(old, 1, Update::Lost).unwrap();
    assert!(driver.borrow_mut().poll().is_none());
    lab.fingerprint.set(2);
    let changed = context(2);
    verify(&mut driver.borrow_mut(), changed);
    let changed_keys = store.connection_keys(
        driver.borrow_mut().take_verified_peer(changed).unwrap(),
        &platform,
    );
    let result = driver.borrow_mut().authenticate(changed, &changed_keys);
    assert_eq!(
        Driver::reconnect(&driver, changed, &changed_keys, &mut control),
        Err(Error::Closed)
    );
    assert_eq!(result, Err(Failure::TrustChanged));
    assert_eq!(control.snapshot().view.phase, Phase::Closed);
    assert_eq!(control.snapshot().context, old);
    lab.fingerprint.set(1);
    assert_eq!(
        driver.borrow_mut().start(context(3), None),
        Err(Failure::TrustChanged)
    );
    assert_eq!(
        control.reconnect(context(3), id(5), &keys),
        Err(Error::Closed)
    );
    assert_eq!(
        (lab.authentications.get(), platform.calls.borrow().len()),
        (1, 2)
    );

    // Only an explicit fresh owner can use the original pin again.
    admit(&store, context(3), 1, &platform).unwrap();
}

pub(super) fn admit(
    store: &Store,
    candidate: Context,
    fingerprint: u8,
    platform: &Keys,
) -> Result<(), Failure> {
    let lab = Lab::default();
    lab.fingerprint.set(fingerprint);
    let mut driver = Driver::new(&lab, FixedClock);
    verify(&mut driver, candidate);
    let keys = store.connection_keys(driver.take_verified_peer(candidate).unwrap(), platform);
    if let Err(reason) = driver.authenticate(candidate, &keys) {
        assert_eq!(lab.authentications.get(), 0);
        return Err(reason);
    }
    synchronize(&mut driver);
    let driver = RefCell::new(driver);
    let stops = Cell::new(0);
    let control = Driver::ready(&driver, candidate, &keys, Audio(&stops), FixedClock).unwrap();
    assert_eq!(control.snapshot().view.phase, Phase::Ready);
    assert!(!control.snapshot().view.microphone_open);
    Ok(())
}

#[test]
fn unpinned_locked_and_plain_ports_never_authenticate() {
    let scope = Scope::new(id(1), id(2));
    let platform = Keys::new(id(31));
    let mut store = Store::default();
    store.register_profile(scope.identity, id(31)).unwrap();
    assert_eq!(
        admit(&store, context(1), 1, &platform),
        Err(Failure::Authentication)
    );
    pin(&mut store, scope, peer(1));
    assert_eq!(
        admit(&store, context(1), 1, &platform),
        Err(Failure::Authentication)
    );
    let lab = Lab::default();
    let mut driver = Driver::new(&lab, FixedClock);
    verify(&mut driver, context(1));
    assert_eq!(
        driver.authenticate(context(1), &platform),
        Err(Failure::Authentication)
    );
    assert_eq!(lab.authentications.get(), 0);
    assert!(platform.calls.borrow().is_empty());
}

fn setup<'a>(
    driver: &RefCell<TestDriver<'_>>,
    candidate: Context,
    store: &'a Store,
    platform: &'a Keys,
) -> impl KeyPort + 'a {
    let mut driver = driver.borrow_mut();
    verify(&mut driver, candidate);
    let keys = store.connection_keys(driver.take_verified_peer(candidate).unwrap(), platform);
    driver.authenticate(candidate, &keys).unwrap();
    synchronize(&mut driver);
    keys
}

#[test]
fn initial_authentication_rechecks_the_registered_handle_before_calling_backend() {
    for result in [Ok(id(32)), Err(Error::KeyUnavailable), Err(Error::Busy)] {
        let (store, platform) = unlocked();
        let lab = Lab::default();
        lab.fingerprint.set(1);
        let mut driver = Driver::new(&lab, FixedClock);
        let candidate = context(1);
        verify(&mut driver, candidate);
        let keys = store.connection_keys(driver.take_verified_peer(candidate).unwrap(), &platform);
        assert!(platform.calls.borrow().is_empty());
        platform.result.set(result);
        let outcome = driver.authenticate(candidate, &keys);
        assert_eq!(lab.authentications.get(), 0);
        assert_eq!(outcome, Err(Failure::Authentication));
        assert_eq!(platform.calls.borrow().len(), 1);
        assert_eq!(driver.phase(), ts6_session::transport::Phase::Closed);
        assert_eq!(driver.start(context(2), None), Err(Failure::Authentication));
    }
}

#[test]
fn reconnect_authentication_rechecks_the_registered_handle_before_calling_backend() {
    for result in [Ok(id(32)), Err(Error::KeyUnavailable), Err(Error::Busy)] {
        let (store, platform) = unlocked();
        let lab = Lab::default();
        lab.fingerprint.set(1);
        let driver = RefCell::new(Driver::new(&lab, FixedClock));
        let stops = Cell::new(0);
        let first = setup(&driver, context(1), &store, &platform);
        let mut control =
            Driver::ready(&driver, context(1), &first, Audio(&stops), FixedClock).unwrap();
        let old = control.snapshot().context;
        control.update(old, 1, Update::Lost).unwrap();
        assert!(driver.borrow_mut().poll().is_none());
        let candidate = context(2);
        verify(&mut driver.borrow_mut(), candidate);
        let keys = store.connection_keys(
            driver.borrow_mut().take_verified_peer(candidate).unwrap(),
            &platform,
        );
        let before = platform.calls.borrow().len();
        platform.result.set(result);
        let outcome = driver.borrow_mut().authenticate(candidate, &keys);
        assert_eq!(lab.authentications.get(), 1);
        assert_eq!(outcome, Err(Failure::Authentication));
        assert_eq!(platform.calls.borrow().len(), before + 1);
        assert_eq!(
            Driver::reconnect(&driver, candidate, &keys, &mut control),
            Err(Error::Closed)
        );
        assert_eq!(control.snapshot().context, old);
        assert_eq!(control.snapshot().view.phase, Phase::Closed);
    }
}

#[test]
fn reconnect_rejects_old_evidence_and_retires_failed_lookups() {
    let (store, platform) = unlocked();
    let lab = Lab::default();
    lab.fingerprint.set(1);
    let driver = RefCell::new(Driver::new(&lab, FixedClock));
    let stops = Cell::new(0);
    let failed = setup(&driver, context(1), &store, &platform);
    platform.result.set(Err(Error::KeyUnavailable));
    assert!(matches!(
        Driver::ready(&driver, context(1), &failed, Audio(&stops), FixedClock),
        Err(Error::KeyUnavailable)
    ));
    assert!(driver.borrow_mut().poll().is_none());

    platform.result.set(Ok(id(31)));
    let first = setup(&driver, context(2), &store, &platform);
    let mut control =
        Driver::ready(&driver, context(2), &first, Audio(&stops), FixedClock).unwrap();
    let old = control.snapshot().context;
    assert_eq!(first.unlock_for_attempt(old), Err(Error::Unverified));
    control.update(old, 1, Update::Lost).unwrap();
    assert!(driver.borrow_mut().poll().is_none());

    for (epoch, result, expected) in [
        (3, Ok(id(31)), Error::Stale),
        (4, Ok(id(32)), Error::KeyUnavailable),
        (5, Err(Error::Busy), Error::Busy),
    ] {
        let candidate = context(epoch);
        platform.result.set(Ok(id(31)));
        let keys = setup(&driver, candidate, &store, &platform);
        platform.result.set(result);
        let before = platform.calls.borrow().len();
        let admission = if epoch == 3 {
            control.reconnect(candidate, id(5), &first)
        } else {
            control.reconnect(candidate, id(5), &keys)
        };
        assert_eq!(admission, Err(expected));
        assert_eq!(
            platform.calls.borrow().len(),
            before + usize::from(epoch != 3)
        );
        assert_eq!(control.snapshot().context, old);
        assert_eq!(control.snapshot().view.phase, Phase::Reconnecting);
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(
            control.reconnect(candidate, id(5), &keys),
            Err(Error::Stale)
        );
        assert_eq!(
            driver.borrow_mut().start(candidate, None),
            Err(Failure::Stale)
        );
    }
    platform.result.set(Ok(id(31)));
    let fresh = setup(&driver, context(6), &store, &platform);
    assert_eq!(lab.handle.get(), Some(id(31)));
    Driver::reconnect(&driver, context(6), &fresh, &mut control).unwrap();
    assert_eq!(control.snapshot().view.phase, Phase::Ready);
    assert!(!control.snapshot().view.microphone_open);
    assert_ne!(control.snapshot().context, old);
}
