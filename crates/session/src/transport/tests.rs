use super::*;
use crate::control::{Control, Outcome, Target, ACK_TIMEOUT_MS};
use crate::ports::mock::{MockAudio, MockKey};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn context() -> Context {
    Context {
        server: id(1),
        identity: id(2),
        epoch: id(3),
    }
}

fn attempt() -> Attempt {
    Attempt {
        server: context().server,
        epoch: context().epoch,
    }
}

fn proof(tag: Attempt, endpoint: SocketAddr) -> AuthenticatedPeer {
    AuthenticatedPeer {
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
    resolved: Cell<Option<Result<(Attempt, SocketAddr), Failure>>>,
    dialed: Cell<Option<SocketAddr>>,
    peer: Cell<Option<Result<AuthenticatedPeer, Failure>>>,
    identity: Cell<Option<Context>>,
    frame: Cell<Option<Result<Frame, Failure>>>,
    sent: Cell<Option<Command>>,
    reject: Cell<Option<Error>>,
    quit_error: Cell<Option<Failure>>,
    quits: Cell<usize>,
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

    fn resolve(&mut self, _: Attempt) -> Result<Lease, Failure> {
        self.resolutions.set(self.resolutions.get() + 1);
        Ok(self.lease())
    }
    fn poll_resolution(&mut self, _: &mut Lease) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        next(&self.resolved)
    }
    fn acquire(&mut self, _: NonZeroU64, endpoint: SocketAddr) -> Result<Lease, Failure> {
        self.dialed.set(Some(endpoint));
        Ok(self.lease())
    }
    fn poll_peer(&mut self, _: &mut Lease) -> Poll<Result<AuthenticatedPeer, Failure>> {
        next(&self.peer)
    }
    fn authenticate(&mut self, _: &mut Lease, context: Context) -> Result<(), Failure> {
        assert!(self.identity.replace(Some(context)).is_none());
        Ok(())
    }
    fn poll_frame(&mut self, _: &mut Lease) -> Poll<Result<Frame, Failure>> {
        next(&self.frame)
    }
    fn send(&mut self, _: &mut Lease, command: Command) -> Result<Lease, Error> {
        if let Some(error) = self.reject.take() {
            return Err(error);
        }
        assert!(self.sent.replace(Some(command)).is_none());
        Ok(self.lease())
    }
    fn quit(&mut self, _: &mut Lease, deadline_ms: u64) -> Result<(), Failure> {
        self.quits.set(self.quits.get() + 1);
        self.deadline.set(deadline_ms);
        self.quit_error.take().map_or(Ok(()), Err)
    }
    fn poll_quit(&mut self, _: &mut Lease) -> Poll<Result<(), Failure>> {
        next(&self.drained)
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
    driver.disconnect(Context {
        identity: id(4),
        ..context()
    });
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
        assert!(driver.authenticate(context()).is_err());
        lab.peer.set(Some(Ok(proof(old, address()))));
        assert_eq!(driver.poll(), None);
        lab.peer.set(Some(Ok(proof(peer, endpoint))));
        assert_eq!(
            driver.poll(),
            Some((context(), Event::Failed(Failure::TrustChanged)))
        );
        assert!(driver.authenticate(context()).is_err());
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
    driver.authenticate(context()).unwrap();
    assert!(driver.authenticate(context()).is_err());
    assert_eq!(lab.identity.get(), Some(context()));
    frame(lab, context(), 1, Incoming::Admitted);
    assert_eq!(driver.poll(), Some((context(), Event::Admitted)));
    assert_eq!(driver.phase(), Phase::Synchronizing);
}

fn ready(driver: &mut TestDriver, lab: &Lab) {
    admit(driver, lab);
    frame(lab, context(), 2, Incoming::Synchronized(id(4)));
    assert_eq!(driver.poll(), Some((context(), Event::Ready(id(4)))));
    assert_eq!(driver.phase(), Phase::Ready);
}

#[test]
fn close_during_sync_or_ready_drives_only_one_quit_to_a_fixed_deadline() {
    for synced in [false, true] {
        let (mut driver, lab, time) = start();
        if synced {
            ready(&mut driver, &lab);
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
        assert!(lab.frame.get().is_some());
        drop(driver);
        assert_eq!(lab.quits.get(), 1);
    }
}

#[test]
fn drop_releases_every_phase_and_only_admitted_connections_quit() {
    for step in 0..=7 {
        let (mut driver, lab, _) = start();
        match step {
            0 => {}
            1 => resolve(&mut driver, &lab),
            2 => {
                resolve(&mut driver, &lab);
                driver.approve(context(), address()).unwrap();
            }
            3 => verify(&mut driver, &lab),
            4 => {
                verify(&mut driver, &lab);
                driver.authenticate(context()).unwrap();
            }
            5 => admit(&mut driver, &lab),
            6 => ready(&mut driver, &lab),
            _ => {
                ready(&mut driver, &lab);
                driver.disconnect(context());
            }
        }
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
    assert_eq!(driver.authenticate(context()), Err(Failure::Timeout));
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
fn stale_and_early_frames_cannot_skip_admission_or_revive_a_terminal_epoch() {
    let (mut driver, lab, _) = start();
    verify(&mut driver, &lab);
    driver.authenticate(context()).unwrap();
    frame(
        &lab,
        Context {
            identity: id(8),
            ..context()
        },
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
    frame(&lab, context(), 3, Incoming::Terminated(Failure::Banned));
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

fn command(request: u64, intent: Intent) -> Command {
    Command {
        schema: SCHEMA,
        context: context(),
        id: id(request),
        intent,
    }
}

fn send(request: u64) -> Command {
    command(
        request,
        Intent::Send {
            target: Target::Channel(id(4)),
            draft: id(7),
        },
    )
}

#[test]
fn only_current_ready_commands_enter_bounded_correlated_slots() {
    let (mut driver, lab, _) = start();
    let first = send(1);
    assert_eq!(driver.enqueue(first), Err(Error::NotReady));
    ready(&mut driver, &lab);
    let old = Context {
        epoch: id(2),
        ..context()
    };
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
            1,
            Intent::Transfer {
                channel: id(4),
                file: id(8)
            }
        )),
        Err(Error::Unsupported)
    );
    assert_eq!(
        driver.enqueue(command(1, Intent::Mute)),
        Err(Error::Unsupported)
    );
    assert_eq!(lab.sent.get(), None);
    frame(
        &lab,
        context(),
        3,
        Incoming::Update(Update::Ack(id(1), true)),
    );
    assert_eq!(driver.poll(), None);
    driver.enqueue(first).unwrap();
    assert_eq!(lab.sent.take(), Some(first));
    assert_eq!(driver.enqueue(first), Err(Error::Duplicate));
    driver.cancel(old, first.id);
    driver.complete(context(), first.id);
    assert_eq!(driver.enqueue(send(2)), Err(Error::Busy));
    for (scope, seq, update) in [
        (old, 90, Update::Ack(id(1), true)),
        (context(), 3, Update::Ack(id(1), true)),
        (
            context(),
            4,
            Update::MoveDenied(id(1), crate::control::MoveDenial::Full),
        ),
        (context(), 5, Update::MicPermission(true)),
        (context(), 6, Update::Ack(id(2), false)),
    ] {
        frame(&lab, scope, seq, Incoming::Update(update));
        assert_eq!(driver.poll(), None);
    }
    let ack = Update::Ack(first.id, true);
    frame(&lab, context(), 7, Incoming::Update(ack));
    assert_eq!(driver.poll(), Some((context(), Event::Update(7, ack))));
    frame(&lab, context(), 8, Incoming::Update(ack));
    assert_eq!(driver.poll(), None);
    driver.complete(old, first.id);
    assert_eq!(lab.live.get(), 2);
    driver.complete(context(), first.id);
    assert_eq!(lab.live.get(), 1);
    assert_eq!(driver.enqueue(first), Err(Error::Duplicate));
    driver.enqueue(send(2)).unwrap();
    driver.cancel(context(), id(2));
    frame(
        &lab,
        context(),
        9,
        Incoming::Update(Update::Ack(id(2), true)),
    );
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.live.get(), 1);
    driver.disconnect(context());
    assert_eq!(driver.enqueue(send(3)), Err(Error::Closed));
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.live.get(), 0);
}

#[test]
fn transport_failure_releases_all_requests_and_sockets_without_replay() {
    let (mut driver, lab, _) = start();
    ready(&mut driver, &lab);
    driver.enqueue(send(1)).unwrap();
    lab.sent.take();
    driver.enqueue(command(2, Intent::Move(id(6)))).unwrap();
    assert_eq!(lab.live.get(), 3);
    lab.frame.set(Some(Err(Failure::Lost)));
    assert_eq!(
        driver.poll(),
        Some((context(), Event::Failed(Failure::Lost)))
    );
    assert_eq!(lab.live.get(), 0);
    assert_eq!(driver.enqueue(send(3)), Err(Error::Closed));
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.resolutions.get(), 1);
    assert_eq!(lab.quits.get(), 0);
}

#[test]
fn control_retires_real_operations_on_placement_timeout_and_close() {
    let (mut driver, lab, time) = start();
    ready(&mut driver, &lab);
    let driver = RefCell::new(driver);
    let keys = MockKey {
        server: context().server,
        identity: context().identity,
        locked: false,
    };
    let mut control = Control::ready(
        context(),
        id(4),
        &keys,
        &driver,
        MockAudio::default(),
        time.clone(),
    )
    .unwrap();
    control.submit(send(1)).unwrap();
    assert_eq!(lab.sent.take(), Some(send(1)));
    time.0.set(ACK_TIMEOUT_MS);
    control.tick();
    assert_eq!(lab.live.get(), 1);
    assert_eq!(
        control.snapshot().view.message.unwrap().outcome,
        Outcome::Uncertain
    );
    control.submit(send(2)).unwrap();
    lab.sent.take();
    control.submit(command(3, Intent::Move(id(5)))).unwrap();
    assert_eq!(lab.live.get(), 2);
    frame(
        &lab,
        context(),
        3,
        Incoming::Update(Update::Ack(id(2), true)),
    );
    assert_eq!(driver.borrow_mut().poll(), None);
    for (seq, update) in [(4, Update::Ack(id(3), true)), (5, Update::Placement(id(5)))] {
        frame(&lab, context(), seq, Incoming::Update(update));
        let event = driver.borrow_mut().poll();
        let Some((scope, Event::Update(sequence, update))) = event else {
            panic!("missing update")
        };
        control.update(scope, sequence, update).unwrap();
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
fn placement_before_ack_does_not_leave_a_move_eligible_for_late_results() {
    let (mut driver, lab, _) = start();
    ready(&mut driver, &lab);
    driver.enqueue(command(1, Intent::Move(id(5)))).unwrap();
    for (seq, update) in [(3, Update::Placement(id(5))), (4, Update::Ack(id(1), true))] {
        frame(&lab, context(), seq, Incoming::Update(update));
        assert_eq!(driver.poll(), Some((context(), Event::Update(seq, update))));
    }
    driver.complete(context(), id(1));
    frame(
        &lab,
        context(),
        5,
        Incoming::Update(Update::MoveConfirmed(id(1), id(6))),
    );
    assert_eq!(driver.poll(), None);
    assert_eq!(lab.live.get(), 1);
}

#[test]
fn backpressure_is_recoverable_but_a_closed_send_drops_the_connection_and_sibling() {
    let (mut driver, lab, _) = start();
    ready(&mut driver, &lab);
    lab.reject.set(Some(Error::Busy));
    assert_eq!(driver.enqueue(send(1)), Err(Error::Busy));
    driver.enqueue(send(1)).unwrap();
    lab.reject.set(Some(Error::Closed));
    assert_eq!(
        driver.enqueue(command(2, Intent::Move(id(5)))),
        Err(Error::Closed)
    );
    assert_eq!(lab.live.get(), 0);
    assert_eq!(driver.phase(), Phase::Closed);
}

#[test]
fn thirty_owner_attempts_reusing_ids_isolate_responses_and_quit_failures() {
    let lab = Rc::new(Lab::default());
    let mut driver = Driver::new(lab.clone(), Time::default());
    let mut previous = context();
    for cycle in 1..=30 {
        let current = Context {
            epoch: id(3 + cycle),
            ..context()
        };
        driver.start(current, None).unwrap();
        let tag = Attempt::from(current);
        lab.resolved.set(Some(Ok((tag, address()))));
        assert_eq!(driver.poll(), Some((current, Event::Resolved(address()))));
        assert_eq!(driver.approve(previous, address()), Err(Failure::Stale));
        driver.approve(current, address()).unwrap();
        lab.peer.set(Some(Ok(proof(tag, address()))));
        assert_eq!(driver.poll(), Some((current, Event::Verified)));
        assert_eq!(driver.authenticate(previous), Err(Failure::Stale));
        driver.authenticate(current).unwrap();
        assert_eq!(lab.identity.take(), Some(current));
        frame(&lab, current, 1, Incoming::Admitted);
        assert_eq!(driver.poll(), Some((current, Event::Admitted)));
        frame(&lab, current, 2, Incoming::Synchronized(id(4)));
        assert_eq!(driver.poll(), Some((current, Event::Ready(id(4)))));
        driver
            .enqueue(Command {
                context: current,
                ..send(1)
            })
            .unwrap();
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
    let (mut driver, lab, time) = start();
    ready(&mut driver, &lab);
    let driver = RefCell::new(driver);
    let keys = MockKey {
        server: context().server,
        identity: context().identity,
        locked: false,
    };
    let mut control =
        Control::ready(context(), id(4), &keys, &driver, MockAudio::default(), time).unwrap();
    control.submit(send(1)).unwrap();
    frame(&lab, context(), 3, Incoming::Update(Update::Lost));
    let event = driver.borrow_mut().poll();
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.live.get(), 0);
    assert_eq!(event, Some((context(), Event::Update(3, Update::Lost))));
    let Some((scope, Event::Update(sequence, update))) = event else {
        unreachable!()
    };
    control.update(scope, sequence, update).unwrap();
    let view = control.snapshot().view;
    assert_eq!(view.phase, crate::control::Phase::Reconnecting);
    assert_eq!(view.message.unwrap().outcome, Outcome::Uncertain);
    frame(
        &lab,
        context(),
        4,
        Incoming::Update(Update::Ack(id(1), true)),
    );
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.resolutions.get(), 1);
    assert_eq!(lab.quits.get(), 0);
}

#[test]
fn failed_control_admission_drains_the_connection_without_a_second_quit() {
    let (mut driver, lab, time) = start();
    ready(&mut driver, &lab);
    let driver = RefCell::new(driver);
    let keys = MockKey {
        server: context().server,
        identity: context().identity,
        locked: true,
    };
    let result = Control::ready(context(), id(4), &keys, &driver, MockAudio::default(), time);
    assert!(matches!(result, Err(Error::KeyUnavailable)));
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(lab.quits.get(), 1);
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(lab.live.get(), 0);
}
