use super::*;
use crate::transport::{
    init1::udp::tests::{FakeSocket, Fixture, ATTEMPT, DEADLINE, ENDPOINT, WRONG_PORT},
    PeerFingerprint, SetupToken,
};
use std::num::NonZeroU64;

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
