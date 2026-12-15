use super::*;
use crate::control::{self, Update};
use crate::ports::mock::{FakeClock, MockAudio, MockKey};
use crate::transport::welcome::{Step, Welcome};
use crate::transport::{Attempt, AuthenticatedPeer, Authentication, Event, FailureOrigin, Frame};
use std::cell::RefCell;
use std::net::SocketAddr;
use std::task::Poll;

const SETUP: SetupToken = SetupToken(31);
const FOREIGN: SetupToken = SetupToken(32);
const MUTED: &[u8] = b"notifyclientupdated clid=7 client_input_muted=1";
const WELCOME_SEQUENCE: u64 = 4;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn candidate() -> Context {
    Context::new(id(1), id(2), id(3))
}

#[derive(Default)]
struct TestBackend {
    next: Option<Frame>,
    update_on_bind: bool,
}

impl Backend for TestBackend {
    type Resolution = ();
    type Connection = ();
    type Request = ();

    fn resolve(&mut self, _: Attempt, _: u64) -> Result<(), Failure> {
        unreachable!()
    }
    fn poll_resolution(&mut self, _: &mut ()) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        unreachable!()
    }
    fn acquire(&mut self, _: NonZeroU64, _: SocketAddr) -> Result<(), Failure> {
        unreachable!()
    }
    fn poll_peer(&mut self, _: &mut ()) -> Poll<Result<AuthenticatedPeer, Failure>> {
        unreachable!()
    }
    fn authenticate(&mut self, _: &mut (), _: &Authentication) -> Result<(), Failure> {
        unreachable!()
    }
    fn bind_context(&mut self, _: &mut (), issued: Context) {
        if self.update_on_bind {
            self.next = Some(Frame {
                context: issued,
                sequence: WELCOME_SEQUENCE + 1,
                incoming: crate::transport::Incoming::Update(Update::MicPermission(false)),
            });
        }
    }
    fn poll_frame(&mut self, _: &mut ()) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        self.next
            .take()
            .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }
    fn send(&mut self, _: &mut (), _: control::Command) -> Result<(), control::Error> {
        unreachable!()
    }
    fn quit(&mut self, _: &mut (), _: u64) -> Result<(), Failure> {
        Ok(())
    }
    fn poll_quit(&mut self, _: &mut ()) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

type TestDriver = Driver<TestBackend, FakeClock>;
type TestControl<'a> = control::Control<&'a RefCell<TestDriver>, MockAudio, FakeClock>;

fn synchronized() -> RefCell<TestDriver> {
    let context = candidate();
    let mut driver = Driver::new(TestBackend::default(), FakeClock::default());
    driver.last = Some(context);
    driver.setup_token = Some(SETUP);
    driver.deadline = 100;
    driver.state = State::Authenticating(
        (),
        Authentication {
            context,
            token: SETUP,
            handle: context.identity,
        },
    );

    let mut welcome = Welcome::new(SETUP);
    let step = welcome
        .receive_ordered(SETUP, id(1), b"initserver aclid=7 client_input_muted=1")
        .unwrap();
    driver.backend.next = Some(Frame {
        context,
        sequence: 1,
        incoming: step.incoming().unwrap(),
    });
    assert_eq!(driver.poll(), Some((context, Event::Admitted)));

    for (sequence, bytes) in [
        (
            2,
            &b"channellist cid=4 cpid=0 channel_order=0 channel_name=Room channel_flag_password=0"
                [..],
        ),
        (
            3,
            &b"notifycliententerview clid=7 ctid=4 client_input_muted=1"[..],
        ),
    ] {
        let step = welcome.receive_ordered(SETUP, id(sequence), bytes).unwrap();
        assert!(matches!(step, Step::Collecting));
    }
    let step = welcome
        .receive_ordered(SETUP, id(WELCOME_SEQUENCE), b"channellistfinished")
        .unwrap();
    driver.backend.next = Some(Frame {
        context,
        sequence: WELCOME_SEQUENCE,
        incoming: step.incoming().unwrap(),
    });
    assert_eq!(driver.poll(), Some((context, Event::Ready(id(4)))));
    RefCell::new(driver)
}

fn admit(driver: &RefCell<TestDriver>) -> TestControl<'_> {
    let context = candidate();
    let keys = MockKey {
        server: context.server,
        identity: context.identity,
        locked: false,
    };
    Driver::ready(
        driver,
        context,
        &keys,
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap()
}

fn admitted() -> (SelfMute, Snapshot) {
    let driver = synchronized();
    let binding = MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).unwrap();
    let control = admit(&driver);
    let snapshot = control.snapshot();
    let mute = binding.bind(&driver.borrow(), snapshot.context).unwrap();
    (mute, snapshot)
}

#[test]
fn only_the_admitted_tree_can_supply_one_binding() {
    let driver = synchronized();
    let mut owner = driver.borrow_mut();
    let first = MuteBinding::prepare(&mut owner, candidate()).unwrap();
    assert_eq!(first.own_slot.0.get(), 7);
    assert_eq!(
        MuteBinding::prepare(&mut owner, candidate()).err(),
        Some(Error::Duplicate)
    );
}

#[test]
fn interruption_in_candidate_queue_retires_mute_even_without_prefetch() {
    let driver = synchronized();
    let binding = MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).unwrap();
    driver.borrow_mut().backend.next = Some(Frame {
        context: candidate(),
        sequence: WELCOME_SEQUENCE + 1,
        incoming: crate::transport::Incoming::Update(Update::Interrupted),
    });
    let control = admit(&driver);
    assert_eq!(
        binding
            .bind(&driver.borrow(), control.snapshot().context)
            .err(),
        Some(Error::NotReady)
    );
}

#[test]
fn welcome_evidence_must_survive_driver_admission() {
    let driver = synchronized();
    if let State::AwaitingControl(_, view, ..) = &mut driver.borrow_mut().state {
        *view = None;
    }
    assert_eq!(
        MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).err(),
        Some(Error::NotReady)
    );

    let driver = synchronized();
    assert_eq!(
        MuteBinding::prepare(&mut driver.borrow_mut(), Context::new(id(1), id(2), id(4))).err(),
        Some(Error::Stale)
    );

    let driver = synchronized();
    driver.borrow_mut().setup_token = Some(FOREIGN);
    assert_eq!(
        MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).err(),
        Some(Error::Stale)
    );

    let driver = synchronized();
    let binding = MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).unwrap();
    assert_eq!(
        binding.bind(&driver.borrow(), candidate()).err(),
        Some(Error::NotReady)
    );

    let driver = synchronized();
    let binding = MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).unwrap();
    let control = admit(&driver);
    assert_ne!(control.snapshot().context, candidate());
    assert_eq!(
        binding.bind(&driver.borrow(), candidate()).err(),
        Some(Error::Stale)
    );

    let driver = synchronized();
    driver.borrow_mut().backend.update_on_bind = true;
    let binding = MuteBinding::prepare(&mut driver.borrow_mut(), candidate()).unwrap();
    let control = admit(&driver);
    assert_eq!(
        binding
            .bind(&driver.borrow(), control.snapshot().context)
            .err(),
        Some(Error::NotReady)
    );
}

#[test]
fn local_gate_submission_and_wire_observation_are_independent() {
    let (mut mute, snapshot) = admitted();
    let context = snapshot.context;
    assert_eq!(
        mute.status(SETUP, snapshot),
        Ok(Status {
            local_mic_closed: true,
            submitted: false,
            observed: None,
        })
    );
    let mut open = snapshot;
    open.view.microphone_open = true;
    assert!(!mute.status(SETUP, open).unwrap().local_mic_closed);
    assert_eq!(
        mute.submit(SETUP, open, |_| panic!()),
        Err(Error::MicrophoneOpen)
    );
    mute.submit(SETUP, snapshot, |bytes| {
        assert_eq!(
            bytes,
            b"clientupdate client_input_muted=1 client_input_hardware=0 client_output_hardware=0"
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(
        mute.submit(SETUP, snapshot, |_| panic!()),
        Err(Error::Duplicate)
    );
    for (sequence, bytes) in [
        (5, &b"error id=0 msg=ok"[..]),
        (6, &b"notifyclientupdated clid=8 client_input_muted=1"[..]),
        (
            7,
            &b"notifyclientupdated clid=7 client_input_hardware=0 client_output_hardware=0"[..],
        ),
    ] {
        mute.receive(SETUP, context, id(sequence), bytes).unwrap();
        let status = mute.status(SETUP, snapshot).unwrap();
        assert!(status.submitted);
        assert_eq!(status.observed, None);
    }
    mute.receive(SETUP, context, id(8), MUTED).unwrap();
    assert_eq!(
        mute.status(SETUP, snapshot).unwrap().observed,
        Some(InputMuteObservation {
            muted: true,
            sequence: id(8),
        })
    );
    mute.receive(
        SETUP,
        context,
        id(9),
        br"notifyclientupdated clid=8 client_input_muted=1|clid=7 client_input_muted=0 client_nickname=Local\sUser",
    ).unwrap();
    assert_eq!(
        mute.status(SETUP, snapshot).unwrap().observed,
        Some(InputMuteObservation {
            muted: false,
            sequence: id(9),
        })
    );
}

#[test]
fn foreign_callbacks_never_advance_the_stream_or_authorize_output() {
    let (mut mute, snapshot) = admitted();
    let (_, foreign) = admitted(); // An independently issued context with identical public IDs.
    for (setup, wrong) in [(FOREIGN, snapshot), (SETUP, foreign)] {
        assert_eq!(
            mute.receive(setup, wrong.context, id(5), MUTED),
            Err(Error::Stale)
        );
        assert_eq!(mute.status(setup, wrong), Err(Error::Stale));
        assert_eq!(mute.submit(setup, wrong, |_| panic!()), Err(Error::Stale));
        assert_eq!(mute.invalidate(setup, wrong.context), Err(Error::Stale));
    }
    mute.receive(SETUP, snapshot.context, id(5), MUTED).unwrap();
    let status = mute.status(SETUP, snapshot).unwrap();
    assert!(!status.submitted);
    assert!(status.observed.unwrap().muted);
    mute.invalidate(SETUP, snapshot.context).unwrap();
    assert_eq!(mute.status(SETUP, snapshot), Err(Error::Lost));
    assert_eq!(
        mute.receive(SETUP, snapshot.context, id(6), MUTED),
        Err(Error::Lost)
    );
}

#[test]
fn stream_faults_revoke_evidence_and_cannot_be_replayed() {
    for (sequence, bytes, error) in [
        (4, MUTED, Error::Duplicate),
        (5, MUTED, Error::Duplicate),
        (7, MUTED, Error::Sequence),
        (6, &b"notifyclientupdated"[..], Error::Malformed),
        (
            6,
            &b"notifyclientupdated client_input_muted=1"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=0 client_input_muted=1"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 clid=8 client_input_muted=1"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 client_input_muted=1 client_input_muted=0"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 client_input_muted=1|clid=7 client_input_muted=0"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 client_input_muted=1|clid=8 client_input_muted=2"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 client_input_muted=01"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 client_input_muted=1 client_input_hardware"[..],
            Error::Malformed,
        ),
        (
            6,
            &br"notifyclientupdated clid=7 client_input_muted=1 client_nickname=bad\x"[..],
            Error::Malformed,
        ),
        (
            6,
            &b"notifyclientupdated clid=7 client_input_muted=1\n"[..],
            Error::Malformed,
        ),
        (6, &b"notifyclientleftview clid=7"[..], Error::Lost),
        (6, &b"notifycliententerview clid=7 ctid=4"[..], Error::Lost),
    ] {
        let (mut mute, snapshot) = admitted();
        let context = snapshot.context;
        mute.receive(SETUP, context, id(5), MUTED).unwrap();
        assert_eq!(
            mute.receive(SETUP, context, id(sequence), bytes),
            Err(error)
        );
        assert_eq!(mute.status(SETUP, snapshot), Err(Error::Lost));
        assert_eq!(mute.receive(SETUP, context, id(6), MUTED), Err(Error::Lost));
        assert_eq!(mute.submit(SETUP, snapshot, |_| panic!()), Err(Error::Lost));
    }
}

#[test]
fn ambiguous_write_retires_the_one_shot_command() {
    let (mut mute, snapshot) = admitted();
    assert_eq!(
        mute.submit(SETUP, snapshot, |_| Err(Failure::Timeout)),
        Err(Error::Write(Failure::Timeout))
    );
    assert_eq!(mute.status(SETUP, snapshot), Err(Error::Lost));
    assert_eq!(mute.submit(SETUP, snapshot, |_| panic!()), Err(Error::Lost));
}
