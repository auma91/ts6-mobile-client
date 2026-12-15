use super::*;
use crate::control::{
    AudioCapture, Capability, Control, Evidence, MoveDenial, Outcome, Permissions,
    Phase as ControlPhase, Target, ACK_TIMEOUT_MS,
};
use crate::ports::mock::{MockAudio, MockKey};
use crate::ports::AudioSource;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

mod files;
mod handoff;
mod terminal;
mod welcome_flow;

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn context() -> Context {
    Context::new(id(1), id(2), id(3))
}

fn attempt() -> Attempt {
    Attempt {
        server: context().server,
        epoch: context().epoch,
    }
}

fn proof(tag: Attempt, endpoint: SocketAddr) -> AuthenticatedPeer {
    AuthenticatedPeer {
        fingerprint: PeerFingerprint::new([1; 32]),
        epoch: tag.epoch,
        server: tag.server,
        endpoint,
    }
}

fn address() -> SocketAddr {
    ([192, 0, 2, 7], 9987).into()
}

#[derive(Clone, Default)]
struct Time(Rc<Cell<u64>>);
impl Clock for Time {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

#[derive(Default)]
struct Lab {
    live: Rc<Cell<usize>>,
    resolutions: Cell<usize>,
    setup_error: Cell<Option<Failure>>,
    failure_on_auth: Cell<Option<Failure>>,
    resolved: Cell<Option<Result<(Attempt, SocketAddr), Failure>>>,
    dialed: Cell<Option<SocketAddr>>,
    peer: Cell<Option<Result<AuthenticatedPeer, Failure>>>,
    identity: Cell<Option<Context>>,
    setup: Cell<Option<SetupToken>>,
    registration: Cell<Option<Context>>,
    updates_on_bind: RefCell<Vec<Update>>,
    failure_on_bind: Cell<Option<Failure>>,
    repeat_frame: Cell<bool>,
    frame_polls: Cell<usize>,
    expire_on_bind: Cell<Option<Time>>,
    expire_on_quit: Cell<Option<Time>>,
    expire_on_callback: Cell<Option<Time>>,
    frame: Cell<Option<Result<Frame, (FailureOrigin, Failure)>>>,
    queued: RefCell<VecDeque<Result<Frame, (FailureOrigin, Failure)>>>,
    sent: Cell<Option<Command>>,
    reject: Cell<Option<Error>>,
    quit_error: Cell<Option<Failure>>,
    quits: Cell<usize>,
    quit_polls: Cell<usize>,
    peer_released: Cell<bool>,
    deadline: Cell<u64>,
    drained: Cell<Option<Result<(), Failure>>>,
}

struct Lease(Rc<Cell<usize>>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}
impl Lab {
    fn has_frame(&self) -> bool {
        let pending = self.frame.take();
        let present = pending.is_some();
        self.frame.set(pending);
        present
    }

    fn advance_clock(&self) {
        if let Some(time) = self.expire_on_callback.take() {
            assert_eq!(time.0.replace(SETUP_TIMEOUT_MS), SETUP_TIMEOUT_MS - 1);
        }
    }

    fn lease(&self) -> Lease {
        self.live.set(self.live.get() + 1);
        Lease(self.live.clone())
    }
}

fn next<T>(slot: &Cell<Option<T>>) -> Poll<T> {
    slot.take().map_or(Poll::Pending, Poll::Ready)
}

impl Backend for Rc<Lab> {
    type Resolution = Lease;
    type Connection = Lease;
    type Request = Lease;

    fn resolve(&mut self, _: Attempt, deadline: u64) -> Result<Lease, Failure> {
        self.resolutions.set(self.resolutions.get() + 1);
        if let Some(time) = self.expire_on_callback.take() {
            time.0.set(deadline);
        }
        self.setup_error
            .take()
            .map_or_else(|| Ok(self.lease()), Err)
    }
    fn poll_resolution(&mut self, _: &mut Lease) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        self.advance_clock();
        next(&self.resolved)
    }
    fn acquire(&mut self, _: NonZeroU64, endpoint: SocketAddr) -> Result<Lease, Failure> {
        self.advance_clock();
        self.dialed.set(Some(endpoint));
        self.setup_error
            .take()
            .map_or_else(|| Ok(self.lease()), Err)
    }
    fn poll_peer(&mut self, _: &mut Lease) -> Poll<Result<AuthenticatedPeer, Failure>> {
        self.advance_clock();
        next(&self.peer)
    }
    fn authenticate(
        &mut self,
        _: &mut Lease,
        authentication: &Authentication,
    ) -> Result<(), Failure> {
        let context = authentication.context();
        let token = authentication.token();
        assert_eq!(authentication.handle(), context.identity);
        assert!(self.identity.replace(Some(context)).is_none());
        self.setup.set(Some(token));
        if let Some(reason) = self.failure_on_auth.take() {
            self.queued
                .borrow_mut()
                .push_back(Err((FailureOrigin::Setup(token), reason)));
        }
        self.advance_clock();
        self.setup_error.take().map_or(Ok(()), Err)
    }
    fn bind_context(&mut self, _: &mut Lease, issued: Context) {
        self.registration.set(Some(issued));
        for (index, update) in self.updates_on_bind.take().into_iter().enumerate() {
            self.queued.borrow_mut().push_back(Ok(Frame {
                context: issued,
                sequence: 3 + index as u64,
                incoming: Incoming::Update(update),
            }));
        }
        if let Some(reason) = self.failure_on_bind.take() {
            self.queued
                .borrow_mut()
                .push_back(Err((FailureOrigin::Bound(issued), reason)));
        }
        if let Some(time) = self.expire_on_bind.take() {
            assert_eq!(time.0.replace(SETUP_TIMEOUT_MS), SETUP_TIMEOUT_MS - 1);
        }
    }
    fn poll_frame(&mut self, _: &mut Lease) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        self.advance_clock();
        self.frame_polls.set(self.frame_polls.get() + 1);
        let pending = self.frame.take();
        if self.repeat_frame.get() {
            let Some(Ok(Frame {
                context,
                sequence,
                incoming: Incoming::Synchronized(channel),
            })) = &pending
            else {
                panic!("expected a repeated placement")
            };
            frame(self, *context, *sequence, Incoming::Synchronized(*channel));
        }
        pending
            .or_else(|| self.queued.borrow_mut().pop_front())
            .map_or(Poll::Pending, Poll::Ready)
    }
    fn send(&mut self, _: &mut Lease, command: Command) -> Result<Lease, Error> {
        if let Some(error) = self.reject.take() {
            return Err(error);
        }
        assert!(self.sent.replace(Some(command)).is_none());
        Ok(self.lease())
    }
    fn quit(&mut self, _: &mut Lease, deadline_ms: u64) -> Result<(), Failure> {
        if let Some(time) = self.expire_on_quit.take() {
            time.0.set(deadline_ms);
        }
        self.quits.set(self.quits.get() + 1);
        self.deadline.set(deadline_ms);
        self.quit_error.take().map_or(Ok(()), Err)
    }
    fn poll_quit(&mut self, _: &mut Lease) -> Poll<Result<(), Failure>> {
        self.advance_clock();
        self.quit_polls.set(self.quit_polls.get() + 1);
        let result = next(&self.drained);
        if result == Poll::Ready(Ok(())) {
            self.peer_released.set(true);
        }
        result
    }
}

type TestDriver = Driver<Rc<Lab>, Time>;
fn start() -> (TestDriver, Rc<Lab>, Time) {
    let lab = Rc::new(Lab::default());
    let time = Time::default();
    let mut driver = Driver::new(lab.clone(), time.clone());
    driver
        .start(context(), NonZeroU16::new(address().port()))
        .unwrap();
    (driver, lab, time)
}

#[test]
fn cancel_drops_the_original_pending_resolution_even_after_many_polls() {
    let (mut driver, lab, _) = start();
    for _ in 0..30 {
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.live.get(), 1);
        assert_eq!(lab.resolutions.get(), 1);
    }
    driver.disconnect(Context::new(id(1), id(4), id(3)));
    assert_eq!(lab.live.get(), 1);
    driver.disconnect(context());
    driver.disconnect(context());
    assert_eq!(lab.live.get(), 0);
    lab.resolved.set(Some(Ok((attempt(), address()))));
    assert_eq!(driver.poll(), None);
    assert_eq!(driver.phase(), Phase::Closed);
    assert!(driver.start(context(), None).is_err());
    assert_eq!(lab.dialed.get(), None);
    assert_eq!(lab.quits.get(), 0);
}

fn resolve(driver: &mut TestDriver, lab: &Lab) {
    let mut srv = address();
    srv.set_port(1234);
    lab.resolved.set(Some(Ok((attempt(), srv))));
    assert_eq!(driver.poll(), Some((context(), Event::Resolved(address()))));
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.dialed.get(), None);
}

#[test]
fn approval_and_authenticated_peer_are_distinct_gates() {
    for (peer, endpoint) in [
        (
            Attempt {
                server: id(99),
                ..attempt()
            },
            address(),
        ),
        (attempt(), ([192, 0, 2, 8], 9987).into()),
    ] {
        let (mut driver, lab, _) = start();
        let old = Attempt {
            epoch: id(1),
            ..attempt()
        };
        lab.resolved.set(Some(Ok((old, address()))));
        assert_eq!(driver.poll(), None);
        assert!(driver.approve(context(), address()).is_err());
        resolve(&mut driver, &lab);
        assert!(driver
            .approve(context(), ([192, 0, 2, 7], 1234).into())
            .is_err());
        assert_eq!(lab.dialed.get(), None);
        driver.approve(context(), address()).unwrap();
        assert_eq!(lab.dialed.get(), Some(address()));
        assert!(driver.authenticate(context(), &keys()).is_err());
        lab.peer.set(Some(Ok(proof(old, address()))));
        assert_eq!(driver.poll(), None);
        lab.peer.set(Some(Ok(proof(peer, endpoint))));
        assert_eq!(
            driver.poll(),
            Some((context(), Event::Failed(Failure::TrustChanged)))
        );
        assert!(driver.authenticate(context(), &keys()).is_err());
        assert_eq!(lab.identity.get(), None);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(driver.phase(), Phase::Closed);
    }
}

fn verify(driver: &mut TestDriver, lab: &Lab) {
    resolve(driver, lab);
    driver.approve(context(), address()).unwrap();
    lab.peer.set(Some(Ok(proof(attempt(), address()))));
    assert_eq!(driver.poll(), Some((context(), Event::Verified)));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.identity.get(), None);
}

fn frame(lab: &Lab, context: Context, sequence: u64, incoming: Incoming) {
    lab.frame.set(Some(Ok(Frame {
        context,
        sequence,
        incoming,
    })));
}

fn admit(driver: &mut TestDriver, lab: &Lab) {
    verify(driver, lab);
    driver.authenticate(context(), &keys()).unwrap();
    assert!(driver.authenticate(context(), &keys()).is_err());
    assert_eq!(lab.identity.get(), Some(context()));
    frame(lab, context(), 1, Incoming::Admitted);
    assert_eq!(driver.poll(), Some((context(), Event::Admitted)));
    assert_eq!(driver.phase(), Phase::Synchronizing);
}

fn synchronize(driver: &mut TestDriver, lab: &Lab) {
    admit(driver, lab);
    frame(lab, context(), 2, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), Some((context(), Event::Ready(id(4)))));
    assert_eq!(driver.phase(), Phase::AwaitingControl);
}

#[test]
fn close_during_sync_or_handoff_drives_only_one_quit_to_a_fixed_deadline() {
    for synced in [false, true] {
        let (mut driver, lab, time) = start();
        if synced {
            synchronize(&mut driver, &lab);
        } else {
            admit(&mut driver, &lab);
        }
        time.0.set(17);
        driver.disconnect(context());
        assert_eq!(driver.phase(), Phase::Closing);
        frame(&lab, context(), 3, Incoming::Synchronized(id(5)));
        time.0.set(16 + QUIT_TIMEOUT_MS);
        driver.disconnect(context());
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.quits.get(), 1);
        assert_eq!(lab.deadline.get(), 17 + QUIT_TIMEOUT_MS);
        assert_eq!(lab.live.get(), 1);
        time.0.set(lab.deadline.get());
        assert_eq!(driver.poll(), None);
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert!(lab.has_frame());
        drop(driver);
        assert_eq!(lab.quits.get(), 1);
    }
}

#[test]
fn setup_quit_uses_only_the_remaining_budget_until_bound() {
    for synced in [false, true] {
        let (mut driver, lab, time) = start();
        if synced {
            synchronize(&mut driver, &lab);
        } else {
            admit(&mut driver, &lab);
        }
        time.0.set(SETUP_TIMEOUT_MS - 1);
        driver.disconnect(context());
        assert_eq!(driver.phase(), Phase::Closing);
        assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
        time.0.set(SETUP_TIMEOUT_MS);
        assert_eq!(driver.poll(), None);
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), 1);
    }

    let (driver, lab, time) = connected();
    time.0.set(SETUP_TIMEOUT_MS - 1);
    let mut control = client(&driver, time.clone());
    time.0.set(SETUP_TIMEOUT_MS);
    control.close();
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS + QUIT_TIMEOUT_MS);
}

fn advance_setup(driver: &mut TestDriver, lab: &Lab, step: usize) {
    match step {
        0 => {}
        1 => resolve(driver, lab),
        2 => {
            resolve(driver, lab);
            driver.approve(context(), address()).unwrap();
        }
        3 => verify(driver, lab),
        4 => {
            verify(driver, lab);
            driver.authenticate(context(), &keys()).unwrap();
        }
        5 => admit(driver, lab),
        6 => synchronize(driver, lab),
        _ => {
            synchronize(driver, lab);
            driver.disconnect(context());
        }
    }
}

#[test]
fn cancelling_setup_is_idempotent_and_cannot_touch_a_bound_connection() {
    for step in 0..=6 {
        let (mut driver, lab, _) = start();
        advance_setup(&mut driver, &lab, step);
        let before = driver.phase();
        let foreign = Context::new(context().server, id(99), context().epoch);
        assert_eq!(driver.cancel_setup(foreign), Err(Failure::Stale));
        assert_eq!(driver.phase(), before);
        let expected = if step < 5 {
            Phase::Closed
        } else {
            Phase::Closing
        };
        assert_eq!(driver.cancel_setup(context()), Ok(expected));
        assert_eq!(driver.cancel_setup(context()), Ok(expected));
        assert_eq!(lab.quits.get(), usize::from(step >= 5));
        lab.drained.set(Some(Ok(())));
        assert_eq!(driver.poll(), None);
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(driver.start(context(), None), Err(Failure::Stale));
        let next = Context::new(context().server, context().identity, id(4));
        driver.start(next, None).unwrap();
        assert_eq!(driver.cancel_setup(context()), Err(Failure::Stale));
        assert_eq!(driver.phase(), Phase::Resolving);
        assert_eq!(driver.cancel_setup(next), Ok(Phase::Closed));
        assert_eq!(lab.live.get(), 0);
    }
    let (driver, lab, time) = connected();
    let owner = client(&driver, time);
    let bound = owner.snapshot().context;
    assert_eq!(
        driver.borrow_mut().cancel_setup(context()),
        Err(Failure::Stale)
    );
    assert_eq!(driver.borrow_mut().cancel_setup(bound), Err(Failure::Stale));
    assert_eq!(driver.borrow().phase(), Phase::Ready);
    assert_eq!(lab.quits.get(), 0);
}

#[test]
fn drop_releases_every_phase_and_only_admitted_connections_quit() {
    for step in 0..=7 {
        let (mut driver, lab, _) = start();
        advance_setup(&mut driver, &lab, step);
        drop(driver);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), usize::from(step >= 5));
    }
}

#[test]
fn setup_expires_even_at_an_explicit_gate_and_sync_timeout_quits() {
    let (mut driver, lab, time) = start();
    verify(&mut driver, &lab);
    time.0.set(SETUP_TIMEOUT_MS);
    assert_eq!(
        driver.authenticate(context(), &keys()),
        Err(Failure::Timeout)
    );
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.identity.get(), None);

    let (mut driver, lab, time) = start();
    admit(&mut driver, &lab);
    time.0.set(SETUP_TIMEOUT_MS);
    frame(&lab, context(), 2, Incoming::Synchronized(id(4)));
    assert_eq!(
        driver.poll(),
        Some((context(), Event::Failed(Failure::Timeout)))
    );
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(driver.poll(), None);
}

#[test]
fn synchronization_returning_at_deadline_never_publishes_ready() {
    for synchronized in [true, false] {
        let (mut driver, lab, time) = start();
        admit(&mut driver, &lab);
        if synchronized {
            frame(&lab, context(), 2, Incoming::Synchronized(id(4)));
        }
        time.0.set(SETUP_TIMEOUT_MS - 1);
        lab.expire_on_callback.set(Some(time));
        assert_eq!(
            driver.poll(),
            Some((context(), Event::Failed(Failure::Timeout)))
        );
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.quits.get(), 1);
        assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(driver.poll(), None);
    }
}

#[test]
fn setup_callbacks_cannot_advance_past_the_absolute_deadline() {
    for phase in [
        Phase::AwaitingApproval,
        Phase::Verifying,
        Phase::Verified,
        Phase::Authenticating,
    ] {
        let (mut driver, lab, time) = start();
        resolve(&mut driver, &lab);
        if phase != Phase::AwaitingApproval {
            driver.approve(context(), address()).unwrap();
            lab.peer.set(Some(Ok(proof(attempt(), address()))));
        }
        if matches!(phase, Phase::Verified | Phase::Authenticating) {
            assert_eq!(driver.poll(), Some((context(), Event::Verified)));
        }
        if phase == Phase::Authenticating {
            driver.authenticate(context(), &keys()).unwrap();
            frame(&lab, context(), 1, Incoming::Admitted);
        }
        time.0.set(SETUP_TIMEOUT_MS - 1);
        lab.expire_on_callback.set(Some(time));
        match phase {
            Phase::AwaitingApproval => {
                assert_eq!(driver.approve(context(), address()), Err(Failure::Timeout))
            }
            Phase::Verified => assert_eq!(
                driver.authenticate(context(), &keys()),
                Err(Failure::Timeout)
            ),
            _ => assert_eq!(
                driver.poll(),
                Some((context(), Event::Failed(Failure::Timeout)))
            ),
        }
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.quits.get(), usize::from(phase == Phase::Authenticating));
        assert_eq!(lab.live.get(), 0);
    }
}

#[test]
fn stale_and_early_frames_cannot_skip_admission_or_revive_a_terminal_epoch() {
    let (mut driver, lab, _) = start();
    verify(&mut driver, &lab);
    driver.authenticate(context(), &keys()).unwrap();
    frame(
        &lab,
        Context::new(id(1), id(8), id(3)),
        99,
        Incoming::Admitted,
    );
    assert_eq!(driver.poll(), None);
    frame(&lab, context(), 1, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), None);
    assert_eq!(driver.phase(), Phase::Authenticating);
    frame(&lab, context(), 2, Incoming::Admitted);
    assert_eq!(driver.poll(), Some((context(), Event::Admitted)));
    frame(&lab, context(), 1, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), None);
    let origin = FailureOrigin::Setup(lab.setup.get().unwrap());
    lab.frame.set(Some(Err((origin, Failure::Banned))));
    assert_eq!(
        driver.poll(),
        Some((context(), Event::Failed(Failure::Banned)))
    );
    frame(&lab, context(), 4, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.resolutions.get(), 1);
    assert_eq!(lab.quits.get(), 0);
}

fn command(context: Context, request: u64, intent: Intent) -> Command {
    Command {
        schema: SCHEMA,
        context,
        id: id(request),
        intent,
    }
}

fn send(context: Context, request: u64) -> Command {
    command(
        context,
        request,
        Intent::Send {
            target: Target::Channel(id(4)),
            draft: id(7),
        },
    )
}

#[test]
fn only_current_ready_commands_enter_bounded_correlated_slots() {
    let (mut driver, lab, time) = start();
    assert_eq!(driver.enqueue(send(context(), 1)), Err(Error::NotReady));
    synchronize(&mut driver, &lab);
    let driver = RefCell::new(driver);
    let control = client(&driver, time);
    let scope = control.snapshot().context;
    let mut driver = driver.borrow_mut();
    let first = send(scope, 1);
    let old = Context::new(id(1), id(2), id(2));
    assert_eq!(
        driver.enqueue(Command {
            context: old,
            ..first
        }),
        Err(Error::Stale)
    );
    assert_eq!(
        driver.enqueue(Command { schema: 0, ..first }),
        Err(Error::Schema)
    );
    assert_eq!(
        driver.enqueue(command(
            scope,
            1,
            Intent::Transfer {
                channel: id(4),
                file: id(8)
            }
        )),
        Err(Error::Unsupported)
    );
    assert_eq!(
        driver.enqueue(command(scope, 1, Intent::Mute)),
        Err(Error::Unsupported)
    );
    assert_eq!(lab.sent.get(), None);
    frame(&lab, scope, 3, Incoming::Update(Update::Ack(id(1), true)));
    assert_eq!(driver.poll(), None);
    driver.enqueue(first).unwrap();
    assert_eq!(lab.sent.take(), Some(first));
    assert_eq!(driver.enqueue(first), Err(Error::Duplicate));
    driver.cancel(old, first.id);
    driver.complete(scope, first.id);
    assert_eq!(driver.enqueue(send(scope, 2)), Err(Error::Busy));
    for (scope, seq, update) in [
        (old, 90, Update::Ack(id(1), true)),
        (scope, 3, Update::Ack(id(1), true)),
        (
            scope,
            4,
            Update::MoveDenied(id(1), crate::control::MoveDenial::Full),
        ),
        (scope, 5, Update::MicPermission(true)),
        (scope, 6, Update::Ack(id(2), false)),
    ] {
        frame(&lab, scope, seq, Incoming::Update(update));
        assert_eq!(driver.poll(), None);
    }
    let ack = Update::Ack(first.id, true);
    frame(&lab, scope, 7, Incoming::Update(ack));
    assert_eq!(driver.poll(), Some((scope, Event::Update(7, ack))));
    frame(&lab, scope, 8, Incoming::Update(ack));
    assert_eq!(driver.poll(), None);
    driver.complete(old, first.id);
    assert_eq!(lab.live.get(), 2);
    driver.complete(scope, first.id);
    assert_eq!(lab.live.get(), 1);
    assert_eq!(driver.enqueue(first), Err(Error::Duplicate));
    driver.enqueue(send(scope, 2)).unwrap();
    driver.cancel(scope, id(2));
    frame(&lab, scope, 9, Incoming::Update(Update::Ack(id(2), true)));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.live.get(), 1);
    driver.disconnect(scope);
    assert_eq!(driver.enqueue(send(scope, 3)), Err(Error::Closed));
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn transport_failure_releases_all_requests_and_sockets_without_replay() {
    let (driver, lab, time) = connected();
    let control = client(&driver, time);
    let scope = control.snapshot().context;
    let mut driver = driver.borrow_mut();
    driver.enqueue(send(scope, 1)).unwrap();
    lab.sent.take();
    driver
        .enqueue(command(scope, 2, Intent::Move(id(6))))
        .unwrap();
    assert_eq!(lab.live.get(), 3);
    lab.frame
        .set(Some(Err((FailureOrigin::Bound(scope), Failure::Lost))));
    assert_eq!(driver.poll(), Some((scope, Event::Failed(Failure::Lost))));
    assert_eq!(lab.live.get(), 0);
    assert_eq!(driver.enqueue(send(scope, 3)), Err(Error::Closed));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.resolutions.get(), 1);
    assert_eq!(lab.quits.get(), 0);
}

fn keys() -> MockKey {
    MockKey {
        server: context().server,
        identity: context().identity,
        locked: false,
    }
}

fn connected() -> (RefCell<TestDriver>, Rc<Lab>, Time) {
    let (mut driver, lab, time) = start();
    synchronize(&mut driver, &lab);
    (RefCell::new(driver), lab, time)
}

#[test]
fn admission_cannot_bind_a_second_synchronized_driver_after_key_lookup() {
    let (first, _, time) = connected();
    let (second, lab, _) = connected();
    let control = client(&first, time);
    let admission = Admission {
        previous: None,
        channel: id(4),
        issued: control.snapshot().context,
        token: first.borrow().setup_token,
        initial: &mut Default::default(),
        handle: context().identity,
    };
    assert_eq!(second.borrow_mut().bind_scope(admission), Err(Error::Stale));
    assert_eq!(lab.registration.get(), None);
    assert_eq!(second.borrow().phase(), Phase::AwaitingControl);
}

fn client(
    driver: &RefCell<TestDriver>,
    time: Time,
) -> Control<&RefCell<TestDriver>, MockAudio, Time> {
    Driver::ready(driver, context(), &keys(), MockAudio::default(), time).unwrap()
}

fn dispatch(
    driver: &RefCell<TestDriver>,
    lab: &Lab,
    control: &mut Control<&RefCell<TestDriver>, impl AudioSource, Time>,
    sequence: u64,
    update: Update,
) {
    let (origin, seq, received) = poll_update(driver, lab, sequence, update);
    assert_eq!(origin, control.snapshot().context);
    control.update(origin, seq, received).unwrap();
}

fn poll_update(
    driver: &RefCell<TestDriver>,
    lab: &Lab,
    sequence: u64,
    update: Update,
) -> (Context, u64, Update) {
    let scope = lab.registration.get().unwrap();
    frame(lab, scope, sequence, Incoming::Update(update));
    let event = driver.borrow_mut().poll();
    let Some((origin, Event::Update(seq, received))) = event else {
        panic!("expected {update:?} at {sequence}, got {event:?}");
    };
    assert_eq!((origin, seq, received), (scope, sequence, update));
    (origin, seq, received)
}

#[test]
fn equal_epoch_drivers_reject_foreign_and_setup_work() {
    let (other, other_lab, time) = connected();
    let first = client(&other, time);
    let foreign = first.snapshot().context;
    let mut unopened = TestDriver::new(Rc::new(Lab::default()), Time::default());
    assert_eq!(unopened.start(foreign, None), Err(Failure::Stale));
    let (driver, lab, time) = connected();
    assert_eq!(
        driver.borrow_mut().enqueue(send(context(), 1)),
        Err(Error::NotReady)
    );
    // Work queued before the handoff must never acquire the new registration.
    frame(&lab, context(), 90, Incoming::Update(Update::Lost));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(lab.has_frame());
    assert!(matches!(
        Driver::ready(
            &driver,
            foreign,
            &keys(),
            MockAudio::default(),
            time.clone()
        ),
        Err(Error::Stale)
    ));
    let mut control = client(&driver, time);
    let scope = control.snapshot().context;
    assert_eq!(lab.registration.get(), Some(scope));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(!lab.has_frame());
    assert_eq!(scope.epoch, foreign.epoch);
    assert_ne!(scope, foreign);
    assert_eq!(lab.identity.get(), other_lab.identity.get());
    let foreign_setup = FailureOrigin::Setup(other_lab.setup.get().unwrap());
    lab.frame.set(Some(Err((foreign_setup, Failure::Kicked))));
    assert_eq!(driver.borrow_mut().poll(), None);
    let message = send(scope, 1);
    control.submit(message).unwrap();
    assert_eq!(lab.sent.take(), Some(message));
    for stale in [context(), foreign] {
        let mut port = driver.borrow_mut();
        assert_eq!(port.enqueue(send(stale, 2)), Err(Error::Stale));
        lab.frame
            .set(Some(Err((FailureOrigin::Bound(stale), Failure::Lost))));
        assert_eq!(port.poll(), None);
        port.cancel(stale, message.id);
        port.disconnect(stale);
        frame(&lab, stale, 99, Incoming::Update(Update::Lost));
        assert_eq!(port.poll(), None);
        assert_eq!(lab.live.get(), 2);
    }
    let ack = Update::Ack(message.id, true);
    frame(&lab, scope, 3, Incoming::Update(ack));
    assert_eq!(
        driver.borrow_mut().poll(),
        Some((scope, Event::Update(3, ack)))
    );
    driver.borrow_mut().complete(foreign, message.id);
    assert_eq!(lab.live.get(), 2);
    control.update(scope, 3, ack).unwrap();
    assert_eq!(
        control.snapshot().view.message.unwrap().outcome,
        Outcome::Accepted
    );
    assert_eq!(lab.live.get(), 1);
}

#[test]
fn handoff_rejects_superseded_placement_before_control_can_send() {
    let (driver, lab, time) = connected();
    frame(
        &lab,
        context(),
        3,
        Incoming::Update(Update::Placement(id(5))),
    );
    assert!(matches!(
        Driver::ready(&driver, context(), &keys(), MockAudio::default(), time),
        Err(Error::WrongTarget)
    ));
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.sent.get(), None);
}

#[test]
fn handoff_preserves_the_first_bound_update_with_its_original_sequence() {
    let (driver, lab, time) = connected();
    let update = Update::Permissions(id(4), Permissions::default());
    lab.updates_on_bind.borrow_mut().push(update);
    let mut control = client(&driver, time);
    let scope = control.snapshot().context;
    assert_eq!(control.submit(send(scope, 1)), Err(Error::NotReady));
    assert_eq!(
        driver.borrow_mut().poll(),
        Some((scope, Event::Update(3, update)))
    );
    control.update(scope, 3, update).unwrap();
    assert_eq!(driver.borrow_mut().poll(), None);
    control.submit(send(scope, 1)).unwrap();
}

#[test]
fn late_setup_move_invalidates_a_backend_that_did_not_seal_the_queue() {
    let (driver, lab, time) = connected();
    let control = client(&driver, time);
    let scope = control.snapshot().context;
    driver.borrow_mut().enqueue(send(scope, 1)).unwrap();
    frame(
        &lab,
        context(),
        3,
        Incoming::Update(Update::Placement(id(5))),
    );
    assert_eq!(
        driver.borrow_mut().poll(),
        Some((scope, Event::Failed(Failure::Protocol)))
    );
    assert_eq!(
        driver.borrow_mut().enqueue(send(scope, 2)),
        Err(Error::Closed)
    );
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(lab.live.get(), 1);
    drop(control);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(lab.peer_released.get());
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.quits.get(), 1);
}

#[test]
fn terminal_denial_survives_closed_send_and_stops_reconnect() {
    // The pre-bind case now rejects admission (see initial_ban_rejects_ready_without_issuing_a_control).
    for setup in [false, true] {
        let (driver, lab, time) = connected();
        let setup_origin = FailureOrigin::Setup(lab.setup.get().unwrap());
        let mut control = client(&driver, time);
        let scope = control.snapshot().context;
        let origin = if setup {
            setup_origin
        } else {
            FailureOrigin::Bound(scope)
        };
        lab.frame.set(Some(Err((origin, Failure::Banned))));
        lab.reject.set(Some(Error::Closed));
        assert_eq!(control.submit(send(scope, 1)), Err(Error::Closed));
        assert_eq!(lab.reject.get(), None);
        assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), 0);
        let next = Context::new(scope.server, scope.identity, id(4));
        assert!(driver.borrow_mut().start(next, None).is_err());
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((scope, Event::Failed(Failure::Banned)))
        );
        assert_eq!(driver.borrow_mut().poll(), None);
        assert_eq!(control.reconnect(next, id(4), &keys()), Err(Error::Closed));
        assert_eq!(lab.resolutions.get(), 1);
    }
}

#[test]
fn a_closed_send_ignores_foreign_denials_and_keeps_link_loss_retryable() {
    let (driver, lab, time) = connected();
    let mut control = client(&driver, time);
    let scope = control.snapshot().context;
    lab.frame.set(Some(Err((
        FailureOrigin::Bound(context()),
        Failure::Banned,
    ))));
    lab.reject.set(Some(Error::Closed));
    assert_eq!(control.submit(send(scope, 1)), Err(Error::Closed));
    assert_eq!(control.snapshot().view.phase, ControlPhase::Reconnecting);
    assert_eq!(driver.borrow_mut().poll(), None);
}

#[test]
fn closing_reconnecting_owner_cancels_lookup_and_approved_connection() {
    for approved in [false, true] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time);
        let scope = control.snapshot().context;
        dispatch(&driver, &lab, &mut control, 3, Update::Lost);
        let next = Context::new(scope.server, scope.identity, id(4));
        driver.borrow_mut().start(next, None).unwrap();
        lab.resolved.set(Some(Ok((next.into(), address()))));
        if approved {
            assert_eq!(
                driver.borrow_mut().poll(),
                Some((next, Event::Resolved(address())))
            );
            driver.borrow_mut().approve(next, address()).unwrap();
            lab.peer.set(Some(Ok(proof(next.into(), address()))));
        }
        driver.borrow_mut().disconnect(scope);
        assert_eq!(lab.live.get(), 1);
        control.close();
        control.close();
        assert_eq!(control.snapshot().view.phase, ControlPhase::Closed);
        assert_eq!(driver.borrow_mut().poll(), None);
        assert_eq!(driver.borrow().phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), 0);
    }
}

#[test]
fn handoff_keeps_a_queued_terminal_error_from_the_same_connection() {
    for reason in [
        Failure::Kicked,
        Failure::Banned,
        Failure::Authentication,
        Failure::TrustChanged,
        Failure::Lost,
    ] {
        let (driver, lab, time) = connected();
        let origin = FailureOrigin::Setup(lab.setup.get().unwrap());
        lab.frame.set(Some(Err((origin, reason))));
        let rejected = Control::ready(
            context(),
            id(4),
            &keys(),
            driver.into_inner(),
            MockAudio::default(),
            time,
        )
        .err()
        .expect("a dead connection cannot become Ready");
        assert_eq!(rejected.error, Error::Closed);
        let mut driver = rejected.transport;
        let next = Context::new(id(1), id(2), id(4));
        assert_eq!(driver.start(next, None), Err(Failure::InvalidState));
        assert_eq!(driver.poll(), Some((context(), Event::Failed(reason))));
        assert_eq!(driver.poll(), None);
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), 0);
        if reason == Failure::Lost {
            driver.start(next, None).unwrap();
        } else {
            assert_eq!(driver.start(next, None), Err(reason));
        }
    }
}

struct SlowKey<'a> {
    time: &'a Time,
    candidate: Context,
    result: Result<NonZeroU64, Error>,
}

impl KeyPort for SlowKey<'_> {
    fn verify_peer(&self, _: SetupToken) -> Result<(), Failure> {
        Ok(())
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, Error> {
        self.unlock_for_attempt(request.context())
    }

    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, Error> {
        panic!("must use the attempt-aware lookup")
    }

    fn unlock_for_attempt(&self, candidate: Context) -> Result<NonZeroU64, Error> {
        assert_eq!(candidate, self.candidate);
        self.time.0.set(SETUP_TIMEOUT_MS);
        self.result
    }
}

#[test]
fn lookup_at_the_setup_deadline_drops_the_connection_before_authentication() {
    let (mut driver, lab, time) = start();
    verify(&mut driver, &lab);
    let slow = SlowKey {
        time: &time,
        candidate: context(),
        result: Ok(context().identity),
    };
    assert_eq!(driver.authenticate(context(), &slow), Err(Failure::Timeout));
    assert_eq!(driver.phase(), Phase::Closed);
    assert_eq!(lab.identity.get(), None);
    assert_eq!(lab.frame_polls.get(), 0);
    assert_eq!(lab.quits.get(), 0);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn a_successful_lookup_of_another_handle_cannot_bind_the_authenticated_connection() {
    struct OtherKey;
    impl KeyPort for OtherKey {
        fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, Error> {
            panic!("unscoped lookup")
        }

        fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, Error> {
            assert_eq!(request.context(), context());
            Ok(id(99))
        }
    }

    let (driver, lab, time) = connected();
    assert!(matches!(
        Driver::ready(&driver, context(), &OtherKey, MockAudio::default(), time),
        Err(Error::KeyUnavailable)
    ));
    assert_eq!(lab.registration.get(), None);
    assert_eq!(lab.quits.get(), 1);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn handoff_cannot_extend_the_setup_deadline_or_bind_an_expired_connection() {
    let (driver, lab, time) = connected();
    assert!(matches!(
        Driver::ready(
            &driver,
            context(),
            &SlowKey {
                time: &time,
                candidate: context(),
                result: Ok(context().identity),
            },
            MockAudio::default(),
            time.clone()
        ),
        Err(Error::Closed)
    ));
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.registration.get(), None);
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn handoff_reconnect_timeout_allows_the_same_owner_to_retry() {
    for expire_in_bind in [false, true] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let old = control.snapshot().context;
        dispatch(&driver, &lab, &mut control, 3, Update::Lost);
        let before = control.snapshot();
        lab.identity.take();
        lab.registration.take();
        let candidate = Context::new(old.server, old.identity, id(4));
        start_next(&mut driver.borrow_mut(), &lab, old, candidate);
        let expired = FailureOrigin::Setup(lab.setup.get().unwrap());
        let result = if expire_in_bind {
            time.0.set(SETUP_TIMEOUT_MS - 1);
            lab.expire_on_bind.set(Some(time.clone()));
            Driver::reconnect(&driver, candidate, &keys(), &mut control)
        } else {
            let slow = SlowKey {
                time: &time,
                candidate,
                result: Ok(candidate.identity),
            };
            Driver::reconnect(&driver, candidate, &slow, &mut control)
        };
        assert_eq!(result, Err(Error::Closed));
        assert_eq!(control.snapshot(), before);
        assert_eq!(control.snapshot().view.phase, ControlPhase::Reconnecting);
        assert_eq!(driver.borrow().phase(), Phase::Closed);
        assert_eq!(lab.registration.take().is_some(), expire_in_bind);
        assert_eq!(lab.quits.get(), 1);
        assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
        assert_eq!(lab.live.get(), 0);

        let next = Context::new(old.server, old.identity, id(5));
        start_next(&mut driver.borrow_mut(), &lab, candidate, next);
        assert_eq!(
            Driver::reconnect(&driver, next, &keys(), &mut control),
            Ok(())
        );
        let issued = control.snapshot().context;
        assert_eq!(issued.epoch, next.epoch);
        assert_eq!(lab.registration.get(), Some(issued));
        lab.frame.set(Some(Err((expired, Failure::Kicked))));
        assert_eq!(driver.borrow_mut().poll(), None);
        control.submit(send(issued, 1)).unwrap();
        assert_eq!(lab.sent.get(), Some(send(issued, 1)));
    }
}

#[test]
fn handoff_failed_unlock_at_deadline_releases_without_a_drain_period() {
    let (driver, lab, time) = connected();
    let slow = SlowKey {
        time: &time,
        candidate: context(),
        result: Err(Error::KeyUnavailable),
    };
    assert!(matches!(
        Driver::ready(
            &driver,
            context(),
            &slow,
            MockAudio::default(),
            time.clone()
        ),
        Err(Error::KeyUnavailable)
    ));
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn handoff_bind_finishing_at_deadline_never_publishes_ready() {
    let (driver, lab, time) = connected();
    time.0.set(SETUP_TIMEOUT_MS - 1);
    lab.expire_on_bind.set(Some(time.clone()));
    assert!(matches!(
        Driver::ready(&driver, context(), &keys(), MockAudio::default(), time),
        Err(Error::Closed)
    ));
    assert!(lab.registration.get().is_some());
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.quits.get(), 1);
    assert_eq!(lab.deadline.get(), SETUP_TIMEOUT_MS);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn duplicate_placement_keeps_move_correlated_until_a_decisive_result() {
    use Update::*;
    let ack = Ack(id(1), true);
    let confirm = MoveConfirmed(id(1), id(5));
    let origin = Placement(id(4));
    let target = Placement(id(5));
    let conflict = Placement(id(6));
    let deny = MoveDenied(id(1), MoveDenial::Full);
    for (updates, channel, outcome) in [
        ([ack, origin, confirm], Some(id(5)), Outcome::Accepted),
        ([origin, ack, target], Some(id(5)), Outcome::Accepted),
        ([target, target, ack], Some(id(5)), Outcome::Accepted),
        ([ack, origin, conflict], Some(id(6)), Outcome::Uncertain),
        (
            [ack, origin, MoveConfirmed(id(1), id(6))],
            None,
            Outcome::Uncertain,
        ),
        ([origin, origin, conflict], Some(id(6)), Outcome::Uncertain),
        ([ack, origin, deny], None, Outcome::Uncertain),
        (
            [target, target, Ack(id(1), false)],
            None,
            Outcome::Uncertain,
        ),
        (
            [origin, origin, deny],
            Some(id(4)),
            Outcome::MoveDenied(MoveDenial::Full),
        ),
    ] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time.clone());
        let scope = control.snapshot().context;
        control
            .submit(command(scope, 1, Intent::Move(id(5))))
            .unwrap();
        for (sequence, update) in (3..).zip(updates) {
            dispatch(&driver, &lab, &mut control, sequence, update);
        }
        let after = control.snapshot();
        assert_eq!(after.view.channel, channel, "{updates:?}");
        assert_eq!(after.view.movement.unwrap().outcome, outcome, "{updates:?}");
        assert_eq!(
            after.view.phase,
            if channel.is_some() {
                ControlPhase::Ready
            } else {
                ControlPhase::Reconnecting
            }
        );
        assert_eq!(control.terminal_receipts(after.cursor()).unwrap().len(), 1);
        assert_eq!(lab.live.get(), 1);
        // A duplicate in the current room carries no new placement.
        let duplicate = MoveConfirmed(id(1), channel.unwrap_or(id(7)));
        for (sequence, late) in (6..).zip([ack, duplicate, deny]) {
            frame(&lab, scope, sequence, Incoming::Update(late));
            assert_eq!(driver.borrow_mut().poll(), None);
        }
        time.0.set(ACK_TIMEOUT_MS);
        control.tick();
        assert_eq!(control.snapshot(), after);
    }
}

#[test]
fn each_confirmed_room_becomes_the_origin_for_the_next_move() {
    let (driver, lab, time) = connected();
    let mut control = client(&driver, time);
    let scope = control.snapshot().context;
    for (request, origin, target) in [(1, 4, 5), (2, 5, 6)] {
        let movement = command(scope, request, Intent::Move(id(target)));
        control.submit(movement).unwrap();
        assert_eq!(lab.sent.take(), Some(movement));
        let seq = request * 4;
        let ack = Update::Ack(movement.id, true);
        dispatch(&driver, &lab, &mut control, seq, ack);
        assert_eq!(lab.live.get(), 1);
        frame(&lab, scope, seq + 1, Incoming::Update(ack));
        assert_eq!(driver.borrow_mut().poll(), None);
        let duplicate = Update::Placement(id(origin));
        dispatch(&driver, &lab, &mut control, seq + 2, duplicate);
        let confirm = Update::MoveConfirmed(movement.id, id(target));
        dispatch(&driver, &lab, &mut control, seq + 3, confirm);
        assert_eq!(control.snapshot().view.channel, Some(id(target)));
    }
}

impl AudioSource for &RefCell<MockAudio> {
    fn start(&mut self, capture: AudioCapture) -> Result<(), Error> {
        self.borrow_mut().start(capture)
    }

    fn stop_and_purge(&mut self) {
        self.borrow_mut().stop_and_purge();
    }
}

#[test]
fn late_paired_placement_after_denial_silences_the_old_room_without_reopening_the_move() {
    let (driver, lab, time) = connected();
    let audio = RefCell::new(MockAudio::default());
    let mut control = Driver::ready(&driver, context(), &keys(), &audio, time).unwrap();
    let scope = control.snapshot().context;
    control
        .submit(command(scope, 1, Intent::Move(id(5))))
        .unwrap();
    dispatch(&driver, &lab, &mut control, 3, Update::Ack(id(1), false));
    let denied = control.snapshot().view.movement.unwrap();
    assert_eq!(denied.outcome, Outcome::Denied);
    let talk = Capability::Available(Evidence::Synthetic);
    dispatch(
        &driver,
        &lab,
        &mut control,
        4,
        Update::Permissions(
            id(4),
            Permissions {
                talk,
                ..Permissions::default()
            },
        ),
    );
    control
        .update(scope, 5, Update::MicPermission(true))
        .unwrap();
    let generation = control.snapshot().view.capture_generation;
    control
        .submit(command(scope, 2, Intent::Press(generation)))
        .unwrap();
    let token = audio.borrow().registration().unwrap();
    assert!(audio.borrow_mut().capture(token, 42));

    let late = Update::MoveConfirmed(id(1), id(5));
    frame(&lab, scope, 4, Incoming::Update(late));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert!(control.can_transmit_audio(token));
    frame(&lab, scope, 6, Incoming::Update(late));
    let (origin, event) = driver.borrow_mut().poll().expect("fresh placement");
    assert_eq!(event, Event::Update(6, Update::Placement(id(5))));
    let Event::Update(seq, update) = event else {
        unreachable!()
    };
    control.update(origin, seq, update).unwrap();
    let after = control.snapshot();
    assert_eq!(after.view.channel, Some(id(5)));
    assert_eq!(after.view.movement, Some(denied));
    assert_eq!(
        control.terminal_receipts(after.cursor()).unwrap(),
        &[denied]
    );
    assert_eq!(after.view.permissions, Permissions::default());
    assert!(!after.view.microphone_open);
    assert!(!control.can_transmit_audio(token));
    assert_eq!(audio.borrow_mut().take(token), None);
    assert!(!audio.borrow_mut().capture(token, 43));
    assert_eq!(
        control.submit(command(scope, 3, Intent::Press(generation))),
        Err(Error::Stale)
    );
}

#[test]
fn late_placement_cannot_acknowledge_a_different_pending_move() {
    for placed in [id(5), id(6)] {
        let (driver, lab, time) = connected();
        let mut control = client(&driver, time);
        let scope = control.snapshot().context;
        control
            .submit(command(scope, 1, Intent::Move(id(5))))
            .unwrap();
        assert_eq!(
            lab.sent.take(),
            Some(command(scope, 1, Intent::Move(id(5))))
        );
        dispatch(&driver, &lab, &mut control, 3, Update::Ack(id(1), false));
        control
            .submit(command(scope, 2, Intent::Move(id(6))))
            .unwrap();
        assert_eq!(
            lab.sent.take(),
            Some(command(scope, 2, Intent::Move(id(6))))
        );
        let late = Update::MoveConfirmed(id(1), placed);
        frame(&lab, scope, 4, Incoming::Update(late));
        let Some((origin, Event::Update(seq, update))) = driver.borrow_mut().poll() else {
            panic!("missing authoritative placement");
        };
        assert_eq!(update, Update::Placement(placed));
        control.update(origin, seq, update).unwrap();
        let view = control.snapshot().view;
        assert_eq!(view.channel, Some(placed));
        let movement = view.movement.unwrap();
        assert_eq!(movement.command.id, id(2));
        if placed == id(6) {
            assert_eq!(movement.outcome, Outcome::Pending);
            dispatch(&driver, &lab, &mut control, 5, Update::Ack(id(2), true));
            assert_eq!(
                control.snapshot().view.movement.unwrap().outcome,
                Outcome::Accepted
            );
        } else {
            assert_eq!(movement.outcome, Outcome::Uncertain);
        }
        assert_eq!(lab.live.get(), 1);
    }
}

#[test]
fn closed_send_revokes_capture_before_submit_returns() {
    let (driver, lab, time) = connected();
    let audio = RefCell::new(MockAudio::default());
    let mut control = Driver::ready(&driver, context(), &keys(), &audio, time.clone()).unwrap();
    let scope = control.snapshot().context;
    let available = Capability::Available(Evidence::Synthetic);
    let permissions = Update::Permissions(
        id(4),
        Permissions {
            talk: available,
            broadcast: available,
        },
    );
    dispatch(&driver, &lab, &mut control, 3, permissions);
    control
        .update(scope, 4, Update::MicPermission(true))
        .unwrap();
    let generation = control.snapshot().view.capture_generation;
    control
        .submit(command(scope, 1, Intent::Press(generation)))
        .unwrap();
    let token = audio.borrow().registration().unwrap();
    assert!(audio.borrow_mut().capture(token, 42));
    control
        .submit(command(scope, 2, Intent::ChooseSource(generation)))
        .unwrap();
    control
        .update(scope, 5, Update::BroadcastResult(id(2), true))
        .unwrap();
    lab.reject.set(Some(Error::Busy));
    assert_eq!(control.submit(send(scope, 3)), Err(Error::Busy));
    assert!(control.can_transmit_audio(token));
    let before = control.snapshot();
    assert_eq!(before.view.share, crate::Share::Live);
    lab.reject.set(Some(Error::Closed));
    assert_eq!(control.submit(send(scope, 3)), Err(Error::Closed));
    assert!(!control.can_transmit_audio(token));
    assert_eq!(audio.borrow().registration(), None);
    assert_eq!(audio.borrow_mut().take(token), None);
    assert!(!audio.borrow_mut().capture(token, 43));
    let after = control.snapshot();
    assert_eq!(after.revision, before.revision + 1);
    assert_eq!(after.view.phase, ControlPhase::Reconnecting);
    assert_eq!(after.view.channel, None);
    assert_eq!(after.view.share, crate::Share::Off);
    assert!(!after.view.microphone_open);
    assert_ne!(
        after.view.capture_generation,
        before.view.capture_generation
    );
    assert_eq!(after.view.message, None);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(lab.quits.get(), 0);
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    time.0.set(ACK_TIMEOUT_MS);
    control.tick();
    assert_eq!(control.snapshot(), after);

    let candidate = Context::new(id(1), id(2), id(4));
    assert_eq!(lab.identity.take(), Some(context()));
    start_next(&mut driver.borrow_mut(), &lab, scope, candidate);
    Driver::reconnect(&driver, candidate, &keys(), &mut control).unwrap();
    let next = control.snapshot().context;
    assert_ne!(next, candidate);
    dispatch(&driver, &lab, &mut control, 3, permissions);
    control
        .update(next, 4, Update::MicPermission(true))
        .unwrap();
    let press = Intent::Press(control.snapshot().view.capture_generation);
    control.submit(command(next, 1, press)).unwrap();
    let fresh = audio.borrow().registration().unwrap();
    assert!(!control.can_transmit_audio(token));
    assert_eq!(
        control.submit(command(scope, 4, Intent::Release)),
        Err(Error::Stale)
    );
    assert_eq!(control.update(scope, 6, Update::Lost), Err(Error::Stale));
    frame(&lab, scope, 6, Incoming::Update(Update::Lost));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(driver.borrow().phase(), Phase::Ready);
    assert!(control.can_transmit_audio(fresh));
    control.submit(command(next, 2, Intent::Release)).unwrap();
    assert!(!control.can_transmit_audio(fresh));
}

#[test]
fn loss_on_a_second_write_retires_only_admitted_work_and_respects_deadlines() {
    let message = Intent::Send {
        target: Target::Server,
        draft: id(7),
    };
    let movement = Intent::Move(id(5));
    for (first, second) in [(message, movement), (movement, message)] {
        for now in [ACK_TIMEOUT_MS - 1, ACK_TIMEOUT_MS] {
            let (driver, lab, time) = connected();
            let mut control = client(&driver, time.clone());
            let scope = control.snapshot().context;
            let admitted = command(scope, 1, first);
            control.submit(admitted).unwrap();
            assert_eq!(lab.sent.take(), Some(admitted));
            if first == movement {
                let ack = Update::Ack(admitted.id, true);
                dispatch(&driver, &lab, &mut control, 3, ack);
            }
            time.0.set(now);
            control.submit(command(scope, 2, Intent::Release)).unwrap();
            assert!(control
                .terminal_receipts(control.snapshot().cursor())
                .unwrap()
                .is_empty());
            lab.reject.set(Some(Error::Closed));
            let result = control.submit(command(scope, 3, second));
            if now == ACK_TIMEOUT_MS && first == movement {
                // The expired move forces resynchronization before another send.
                assert_eq!(result, Err(Error::NotReady));
                assert_eq!(lab.reject.get(), Some(Error::Closed));
                assert_eq!(lab.quits.get(), 1);
                time.0.set(lab.deadline.get());
                assert_eq!(driver.borrow_mut().poll(), None);
            } else {
                assert_eq!(result, Err(Error::Closed));
                assert_eq!(lab.reject.get(), None);
                assert_eq!(lab.quits.get(), 0);
            }
            assert_eq!(driver.borrow().phase(), Phase::Closed);
            assert_eq!(lab.live.get(), 0);
            let after = control.snapshot();
            assert_eq!(after.view.phase, ControlPhase::Reconnecting);
            let receipts = control.terminal_receipts(after.cursor()).unwrap();
            assert_eq!(receipts.len(), 1);
            assert_eq!(receipts[0].command, admitted);
            assert_eq!(receipts[0].outcome, Outcome::Uncertain);
            time.0.set(ACK_TIMEOUT_MS * 2);
            control.tick();
            assert_eq!(control.snapshot(), after);
        }
    }
}

#[test]
fn control_retires_real_operations_on_placement_timeout_and_close() {
    let (driver, lab, time) = connected();
    let mut control = client(&driver, time.clone());
    let scope = control.snapshot().context;
    control.submit(send(scope, 1)).unwrap();
    assert_eq!(lab.sent.take(), Some(send(scope, 1)));
    time.0.set(ACK_TIMEOUT_MS);
    control.tick();
    assert_eq!(lab.live.get(), 1);
    assert_eq!(
        control.snapshot().view.message.unwrap().outcome,
        Outcome::Uncertain
    );
    control.submit(send(scope, 2)).unwrap();
    lab.sent.take();
    control
        .submit(command(scope, 3, Intent::Move(id(5))))
        .unwrap();
    assert_eq!(lab.live.get(), 2);
    frame(&lab, scope, 3, Incoming::Update(Update::Ack(id(2), true)));
    assert_eq!(driver.borrow_mut().poll(), None);
    for (seq, update) in [(4, Update::Ack(id(3), true)), (5, Update::Placement(id(5)))] {
        dispatch(&driver, &lab, &mut control, seq, update);
        assert_eq!(lab.live.get(), 1);
    }
    let view = control.snapshot().view;
    assert_eq!(view.channel, Some(id(5)));
    assert_eq!(view.message.unwrap().outcome, Outcome::Uncertain);
    assert_eq!(view.movement.unwrap().outcome, Outcome::Accepted);
    control.close();
    drop(control);
    assert_eq!(lab.quits.get(), 1);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn placement_before_ack_keeps_only_the_new_placement_from_a_late_result() {
    let (driver, lab, time) = connected();
    let control = client(&driver, time);
    let scope = control.snapshot().context;
    let mut driver = driver.borrow_mut();
    driver
        .enqueue(command(scope, 1, Intent::Move(id(5))))
        .unwrap();
    for (seq, update) in [(3, Update::Placement(id(5))), (4, Update::Ack(id(1), true))] {
        frame(&lab, scope, seq, Incoming::Update(update));
        assert_eq!(driver.poll(), Some((scope, Event::Update(seq, update))));
    }
    driver.complete(scope, id(1));
    frame(
        &lab,
        scope,
        5,
        Incoming::Update(Update::MoveConfirmed(id(1), id(6))),
    );
    assert_eq!(
        driver.poll(),
        Some((scope, Event::Update(5, Update::Placement(id(6)))))
    );
    assert_eq!(lab.live.get(), 1);
}

#[test]
fn backpressure_is_recoverable_but_a_closed_send_drops_the_connection_and_sibling() {
    let (driver, lab, time) = connected();
    let control = client(&driver, time);
    let scope = control.snapshot().context;
    let mut driver = driver.borrow_mut();
    lab.reject.set(Some(Error::Busy));
    assert_eq!(driver.enqueue(send(scope, 1)), Err(Error::Busy));
    driver.enqueue(send(scope, 1)).unwrap();
    lab.reject.set(Some(Error::Closed));
    assert_eq!(
        driver.enqueue(command(scope, 2, Intent::Move(id(5)))),
        Err(Error::Closed)
    );
    assert_eq!(lab.live.get(), 0);
    assert_eq!(driver.phase(), Phase::Closed);
}

fn authenticate_next(driver: &mut TestDriver, lab: &Lab, previous: Context, current: Context) {
    driver.start(current, None).unwrap();
    let tag = Attempt::from(current);
    lab.resolved.set(Some(Ok((tag, address()))));
    assert_eq!(driver.poll(), Some((current, Event::Resolved(address()))));
    assert_eq!(driver.approve(previous, address()), Err(Failure::Stale));
    driver.approve(current, address()).unwrap();
    lab.peer.set(Some(Ok(proof(tag, address()))));
    assert_eq!(driver.poll(), Some((current, Event::Verified)));
    assert_eq!(driver.authenticate(previous, &keys()), Err(Failure::Stale));
    driver.authenticate(current, &keys()).unwrap();
    assert_eq!(lab.identity.take(), Some(current));
}

fn admit_next(driver: &mut TestDriver, lab: &Lab, previous: Context, current: Context) {
    authenticate_next(driver, lab, previous, current);
    frame(lab, current, 1, Incoming::Admitted);
    assert_eq!(driver.poll(), Some((current, Event::Admitted)));
}

fn start_next(driver: &mut TestDriver, lab: &Lab, previous: Context, current: Context) {
    admit_next(driver, lab, previous, current);
    frame(lab, current, 2, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), Some((current, Event::Ready(id(4)))));
}

#[test]
fn thirty_owner_attempts_reusing_ids_isolate_responses_and_quit_failures() {
    let lab = Rc::new(Lab::default());
    let driver = RefCell::new(Driver::new(lab.clone(), Time::default()));
    let mut previous = context();
    for cycle in 1..=30 {
        let current = Context::new(id(1), id(2), id(3 + cycle));
        start_next(&mut driver.borrow_mut(), &lab, previous, current);
        let control = Driver::ready(
            &driver,
            current,
            &keys(),
            MockAudio::default(),
            Time::default(),
        )
        .unwrap();
        let current = control.snapshot().context;
        let mut driver = driver.borrow_mut();
        driver.enqueue(send(current, 1)).unwrap();
        lab.sent.take();
        driver.disconnect(previous);
        driver.cancel(previous, id(1));
        frame(
            &lab,
            previous,
            77,
            Incoming::Update(Update::Ack(id(1), true)),
        );
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.live.get(), 2);
        if cycle % 2 == 0 {
            lab.quit_error.set(Some(Failure::Lost));
        }
        driver.disconnect(current);
        driver.disconnect(current);
        if cycle % 2 == 1 {
            assert_eq!(lab.live.get(), 1);
            lab.drained.set(Some(Err(Failure::Lost)));
            assert_eq!(driver.poll(), None);
        }
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.quits.get(), cycle as usize);
        assert_eq!(lab.resolutions.get(), cycle as usize);
        previous = current;
    }
}

#[test]
fn invalid_and_failed_resolution_never_acquire() {
    for result in [
        Err(Failure::Resolution),
        Ok((attempt(), ([0, 0, 0, 0], 9987).into())),
        Ok((attempt(), ([224, 0, 0, 7], 9987).into())),
        Ok((attempt(), ([192, 0, 2, 7], 0).into())),
    ] {
        let lab = Rc::new(Lab::default());
        let mut driver = Driver::new(lab.clone(), Time::default());
        driver.start(context(), None).unwrap();
        lab.resolved.set(Some(result));
        assert_eq!(
            driver.poll(),
            Some((
                context(),
                Event::Failed(result.err().unwrap_or(Failure::Endpoint))
            ))
        );
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(lab.live.get(), 0);
        assert_eq!(lab.dialed.get(), None);
    }
}

#[test]
fn link_loss_invalidates_before_control_receives_the_ordered_update() {
    let (driver, lab, time) = connected();
    let mut control = client(&driver, time);
    let scope = control.snapshot().context;
    control.submit(send(scope, 1)).unwrap();
    frame(&lab, scope, 3, Incoming::Update(Update::Lost));
    let event = driver.borrow_mut().poll();
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(event, Some((scope, Event::Update(3, Update::Lost))));
    let Some((scope, Event::Update(sequence, update))) = event else {
        unreachable!()
    };
    control.update(scope, sequence, update).unwrap();
    let view = control.snapshot().view;
    assert_eq!(view.phase, crate::control::Phase::Reconnecting);
    assert_eq!(view.message.unwrap().outcome, Outcome::Uncertain);
    frame(&lab, scope, 4, Incoming::Update(Update::Ack(id(1), true)));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.resolutions.get(), 1);
    assert_eq!(lab.quits.get(), 0);
}

#[test]
fn failed_control_admission_drains_the_connection_without_a_second_quit() {
    let (mut driver, lab, time) = start();
    synchronize(&mut driver, &lab);
    let driver = RefCell::new(driver);
    let keys = MockKey {
        server: context().server,
        identity: context().identity,
        locked: true,
    };
    let result = Driver::ready(&driver, context(), &keys, MockAudio::default(), time);
    assert!(matches!(result, Err(Error::KeyUnavailable)));
    assert_eq!(lab.registration.get(), None);
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(lab.quits.get(), 1);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.live.get(), 0);
}
