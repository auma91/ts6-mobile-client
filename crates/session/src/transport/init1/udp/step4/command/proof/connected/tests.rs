use super::*;
use crate::transport::{
    init1::udp::tests::{FakeSocket, Fixture, ATTEMPT, DEADLINE, ENDPOINT, WRONG_PORT},
    PeerFingerprint,
};
use std::num::NonZeroU64;

const END: Duration = Duration::from_millis(DEADLINE);
const LOCAL: SocketAddr = SocketAddr::new(ENDPOINT.ip(), 40000);

fn held(fixture: &mut Fixture, clock: &UdpSetupClock) -> CommandSocket<UdpSetupClock, FakeSocket> {
    let socket = super::super::tests::handoff(fixture);
    CommandSocket {
        bound: socket.bound,
        clock: clock.clone(),
        deadline_ms: socket.deadline_ms,
    }
}

// Independent synthetic evidence for a session with the same numeric scope.
fn peer() -> VerifiedPeer {
    VerifiedPeer {
        context: Context::new(ATTEMPT.server, NonZeroU64::MIN, ATTEMPT.epoch),
        token: SetupToken::allocate().unwrap(),
        fingerprint: PeerFingerprint::new([4; 32]),
        endpoint: ENDPOINT,
        client_init_taken: false,
    }
}

fn evidence() -> (SetupBinding, Authentication, LiveSetup) {
    let mut peer = peer();
    let auth = Authentication {
        context: peer.context(),
        token: peer.token,
        handle: NonZeroU64::MIN,
    };
    let sample = LiveSetup {
        context: peer.context(),
        token: peer.token,
        endpoint: ENDPOINT,
        fingerprint: peer.fingerprint(),
    };
    (peer.take_client_init_binding().unwrap(), auth, sample)
}

#[test]
fn verifier_requires_matching_clock_deadline_attempt_and_both_addresses() {
    let mut fixture = Fixture::connected();
    let clock = UdpSetupClock::start();
    let socket = held(&mut fixture, &clock);
    let mut candidate = peer();
    let check = |local, clock: &UdpSetupClock, deadline, candidate: &VerifiedPeer| {
        check_driver(&socket, local, clock, deadline, candidate)
    };
    assert_eq!(check(Some(LOCAL), &clock, DEADLINE, &candidate), Ok(()));
    assert_eq!(
        check(Some(LOCAL), &UdpSetupClock::start(), DEADLINE, &candidate),
        Err(Failure::Stale)
    );
    assert_eq!(
        check(Some(LOCAL), &clock, DEADLINE + 1, &candidate),
        Err(Failure::Stale)
    );
    for local in [None, Some(WRONG_PORT)] {
        assert_eq!(
            check(local, &clock, DEADLINE, &candidate),
            Err(Failure::Endpoint)
        );
    }
    candidate.endpoint = WRONG_PORT;
    assert_eq!(
        check(Some(LOCAL), &clock, DEADLINE, &candidate),
        Err(Failure::Endpoint)
    );
    candidate.endpoint = ENDPOINT;
    candidate.context.epoch = NonZeroU64::new(2).unwrap();
    assert_eq!(
        check(Some(LOCAL), &clock, DEADLINE, &candidate),
        Err(Failure::Stale)
    );
    fixture.io.borrow_mut().peer = Some(WRONG_PORT);
    assert_eq!(
        check(Some(LOCAL), &clock, DEADLINE, &peer()),
        Err(Failure::Endpoint)
    );
}

#[test]
fn missing_stamp_wrong_token_and_extended_deadline_fail_before_authority() {
    let (setup, auth, _) = evidence();
    let (other, foreign, _) = evidence();
    for (stamp, binding, authentication, end) in [
        (None, &setup, &auth, END),
        (Some(foreign.token()), &setup, &auth, END),
        (Some(auth.token()), &other, &auth, END),
        (Some(auth.token()), &other, &foreign, END),
        (
            Some(auth.token()),
            &setup,
            &auth,
            END + Duration::from_nanos(1),
        ),
    ] {
        let mut fixture = Fixture::connected();
        let socket = held(&mut fixture, &UdpSetupClock::start());
        assert!(matches!(
            Link::new(socket, LOCAL, stamp, binding, authentication, end, || {
                panic!("foreign setup")
            }),
            Err(Failure::Stale)
        ));
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn rejects_wrong_path_or_withdrawal_at_handoff() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Loopback,
        WrongLocal,
        Withdrawal,
        MissingPeer,
        FutureSample,
    }
    for (case, reason) in [
        (Case::Loopback, Failure::Endpoint),
        (Case::WrongLocal, Failure::Endpoint),
        (Case::Withdrawal, Failure::Stale),
        (Case::MissingPeer, Failure::Endpoint),
        (Case::FutureSample, Failure::Stale),
    ] {
        let mut fixture = if matches!(case, Case::Loopback) {
            Fixture::new()
        } else {
            Fixture::connected()
        };
        let local = if matches!(case, Case::WrongLocal) {
            WRONG_PORT
        } else {
            LOCAL
        };
        let clock = UdpSetupClock::start();
        let socket = held(&mut fixture, &clock);
        let (binding, auth, live) = evidence();
        let sample = || {
            match case {
                Case::Withdrawal => return None,
                Case::MissingPeer => fixture.io.borrow_mut().peer = None,
                Case::FutureSample => return Some((live, Duration::MAX)),
                Case::Loopback | Case::WrongLocal => {}
            }
            Some((live, clock.elapsed()))
        };
        let result = Link::new(
            socket,
            local,
            Some(auth.token()),
            &binding,
            &auth,
            END,
            sample,
        );
        assert_eq!(result.err(), Some(reason), "{case:?}");
        assert!(fixture.io.borrow().dropped, "{case:?}");
    }
}

fn connected(fixture: &mut Fixture) -> (Option<Link<FakeSocket>>, UdpSetupClock, LiveSetup) {
    let clock = UdpSetupClock::start();
    let socket = held(fixture, &clock);
    let (binding, auth, live) = evidence();
    let link = Link::new(
        socket,
        LOCAL,
        Some(auth.token()),
        &binding,
        &auth,
        END,
        || Some((live, clock.elapsed())),
    )
    .unwrap();
    (Some(link), clock, live)
}

#[test]
fn live_check_keeps_the_socket_without_packet_io_and_retires_on_withdrawal() {
    let mut fixture = Fixture::connected();
    let (mut active, clock, live) = connected(&mut fixture);
    let counts = || {
        let io = fixture.io.borrow();
        (io.sends.len(), io.receives)
    };
    let initial = counts();
    Link::check_live(&mut active, || Ok((live, clock.elapsed()))).unwrap();
    assert!(active.is_some());
    assert!(!fixture.io.borrow().dropped);
    assert_eq!(
        Link::check_live(&mut active, || Err(ErrorKind::PermissionDenied.into()))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    assert!(active.is_none());
    assert!(fixture.io.borrow().dropped);
    assert_eq!(
        Link::check_live(&mut active, || panic!("retired link sampled authority"))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(counts(), initial);
}

#[test]
fn live_check_rejects_changed_authority_path_or_clock() {
    #[derive(Debug)]
    enum Case {
        Context,
        Token,
        Fingerprint,
        Endpoint,
        Peer,
        FutureSample,
    }
    for case in [
        Case::Context,
        Case::Token,
        Case::Fingerprint,
        Case::Endpoint,
        Case::Peer,
        Case::FutureSample,
    ] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, mut live) = connected(&mut fixture);
        let result = Link::check_live(&mut active, || {
            match case {
                Case::Context => live.context.epoch = NonZeroU64::new(2).unwrap(),
                Case::Token => live.token = peer().token,
                Case::Fingerprint => live.fingerprint = PeerFingerprint::new([5; 32]),
                Case::Endpoint => live.endpoint = WRONG_PORT,
                Case::Peer => fixture.io.borrow_mut().peer = Some(WRONG_PORT),
                Case::FutureSample => return Ok((live, Duration::MAX)),
            }
            Ok((live, clock.elapsed()))
        });
        assert_eq!(
            result.unwrap_err().kind(),
            ErrorKind::PermissionDenied,
            "{case:?}"
        );
        assert!(active.is_none(), "{case:?}");
        assert!(fixture.io.borrow().dropped, "{case:?}");
    }
}

#[test]
fn live_check_retires_an_expired_link() {
    let mut fixture = Fixture::connected();
    let (mut active, _, live) = connected(&mut fixture);
    // Simulate elapsed time at the original deadline without sleeping.
    let expired = UdpSetupClock(Rc::new(Instant::now() - END));
    active.as_mut().unwrap().held.clock = expired.clone();
    let result = Link::check_live(&mut active, || Ok((live, expired.elapsed())));
    assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
    assert!(active.is_none());
    assert!(fixture.io.borrow().dropped);
}
