use super::*;
use std::{net::SocketAddrV6, num::NonZeroU32};

const LOCAL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000);

fn opening(time: &Time, endpoint: SocketAddr) -> Opening<Time> {
    let mut resolver = Resolver::new(
        ATTEMPT.server,
        &endpoint.to_string(),
        NoDns,
        time.clone(),
        DEADLINE,
    )
    .unwrap();
    let mut resolution = resolver.resolve(ATTEMPT, DEADLINE).unwrap();
    assert_eq!(
        resolver.poll_resolution(&mut resolution),
        Poll::Ready(Ok((ATTEMPT, endpoint)))
    );
    let build = ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[3; 64], 1).unwrap();
    resolver
        .begin_init1(ATTEMPT.epoch, endpoint, &build, 120, NONCE)
        .unwrap()
}

fn connected_io() -> Rc<RefCell<Io>> {
    Rc::new(RefCell::new(Io {
        local: Some(LOCAL),
        peer: Some(ENDPOINT),
        ..Io::default()
    }))
}

fn revision_opening(time: &Time) -> Opening<Time> {
    let revision = NonZeroU32::new(81).unwrap();
    if cfg!(windows) {
        let mut resolver = resolver(time);
        resolve(&mut resolver);
        resolver
            .begin_clientek(ATTEMPT.epoch, ENDPOINT, revision, 120, NONCE)
            .unwrap()
    } else {
        Opening::from_revision(
            time.clone(),
            ATTEMPT,
            ENDPOINT,
            DEADLINE,
            revision,
            120,
            NONCE,
        )
    }
}

impl Fixture {
    pub(in crate::transport::init1::udp) fn connected() -> Self {
        let time = Time::default();
        let opening = opening(&time, ENDPOINT);
        Self::adopt(time, opening, Mode::Connected)
    }

    pub(in crate::transport::init1::udp) fn clientek() -> Self {
        let time = Time::default();
        let opening = revision_opening(&time);
        Self::adopt(time, opening, Mode::ClientEk)
    }

    fn adopt(time: Time, opening: Opening<Time>, mode: Mode) -> Self {
        let io = connected_io();
        let exchange =
            Exchange::adopt_connected(opening, ATTEMPT, ENDPOINT, FakeSocket(io.clone()), mode)
                .unwrap();
        assert!(io.borrow().nonblocking);
        assert!(io.borrow().sends.is_empty());
        assert_eq!(io.borrow().receives, 0);
        Self {
            time,
            io,
            active: Some(exchange),
        }
    }
}

fn rejects(
    opening: Opening<Time>,
    attempt: Attempt,
    endpoint: SocketAddr,
    io: Rc<RefCell<Io>>,
    expected: Failure,
) {
    let result = Exchange::adopt_connected(
        opening,
        attempt,
        endpoint,
        FakeSocket(io.clone()),
        Mode::Connected,
    );
    assert_eq!(result.err(), Some(expected));
    let io = io.borrow();
    assert!(io.dropped);
    assert!(io.sends.is_empty());
    assert_eq!(io.receives, 0);
}

#[test]
fn connected_adoption_rejects_mismatched_build_provenance_before_io() {
    let time = Time::default();
    for (opening, mode) in [
        (revision_opening(&time), Mode::Connected),
        (opening(&time, ENDPOINT), Mode::ClientEk),
    ] {
        let io = connected_io();
        let result =
            Exchange::adopt_connected(opening, ATTEMPT, ENDPOINT, FakeSocket(io.clone()), mode);
        assert_eq!(result.err(), Some(Failure::InvalidState));
        let io = io.borrow();
        assert!(!io.nonblocking);
        assert_eq!(io.receives, 0);
        assert!(io.sends.is_empty());
        assert!(io.dropped);
    }
}

#[test]
fn stale_or_redirected_setup_never_uses_the_socket() {
    let time = Time::default();
    let other = NonZeroU64::new(2).unwrap();
    for attempt in [
        Attempt {
            epoch: other,
            ..ATTEMPT
        },
        Attempt {
            server: other,
            ..ATTEMPT
        },
    ] {
        rejects(
            opening(&time, ENDPOINT),
            attempt,
            ENDPOINT,
            connected_io(),
            Failure::Stale,
        );
    }
    let io = connected_io();
    io.borrow_mut().peer = Some(WRONG_PORT);
    rejects(
        opening(&time, ENDPOINT),
        ATTEMPT,
        WRONG_PORT,
        io,
        Failure::Endpoint,
    );

    for start in [DEADLINE, DEADLINE - 1] {
        let time = Time::default();
        let fresh = opening(&time, ENDPOINT);
        time.0.set(start);
        time.1.set(1);
        rejects(fresh, ATTEMPT, ENDPOINT, connected_io(), Failure::Timeout);
    }
}

#[test]
fn rejects_every_stage_after_the_first_offer_even_before_a_send() {
    for stage in 0..4 {
        let mut used = opening(&Time::default(), ENDPOINT);
        used.outbound().unwrap().unwrap();
        if stage >= 1 {
            used.receive(ATTEMPT, ENDPOINT, &cookie()).unwrap();
        }
        if stage >= 2 {
            used.outbound().unwrap().unwrap();
        }
        if stage >= 3 {
            used.receive(ATTEMPT, ENDPOINT, &challenge())
                .unwrap()
                .unwrap();
        }
        rejects(
            used,
            ATTEMPT,
            ENDPOINT,
            connected_io(),
            Failure::InvalidState,
        );
    }
}

#[test]
fn requires_exact_peer_matching_family_and_unscoped_addresses() {
    let v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), ENDPOINT.port());
    let scoped = SocketAddr::V6(SocketAddrV6::new(
        Ipv6Addr::LOCALHOST,
        ENDPOINT.port(),
        0,
        1,
    ));
    for (endpoint, peer, local) in [
        (ENDPOINT, None, LOCAL),
        (ENDPOINT, Some(WRONG_PORT), LOCAL),
        (ENDPOINT, Some(v6), LOCAL),
        (ENDPOINT, Some(ENDPOINT), v6),
        (v6, Some(v6), scoped),
        (v6, Some(scoped), v6),
        (scoped, Some(scoped), v6),
    ] {
        let mut fresh = opening(
            &Time::default(),
            if endpoint.is_ipv4() { ENDPOINT } else { v6 },
        );
        // Simulate even a scoped original, which the resolver cannot produce.
        fresh.endpoint = endpoint;
        let io = connected_io();
        io.borrow_mut().peer = peer;
        io.borrow_mut().local = Some(local);
        rejects(fresh, ATTEMPT, endpoint, io, Failure::Endpoint);
    }
}

#[test]
fn peer_change_before_receive_or_after_drain_prevents_hello() {
    for after_drain in [false, true] {
        let mut fixture = Fixture::connected();
        if after_drain {
            fixture.io.borrow_mut().peer_after_receive = Some(WRONG_PORT);
        } else {
            fixture.io.borrow_mut().peer = Some(WRONG_PORT);
        }
        assert!(matches!(
            fixture.poll(),
            Poll::Ready(Err(Failure::Endpoint))
        ));
        let io = fixture.io.borrow();
        assert_eq!(io.receives, usize::from(after_drain));
        assert!(io.sends.is_empty());
        assert!(io.dropped);
    }
}

#[test]
fn disconnected_socket_cannot_fall_back_to_loopback_writes_after_handoff() {
    let mut fixture = Fixture::connected();
    let mut active = Some(Step4::new(fixture.handoff(challenge())));
    let mut provider = PublicInputs::default();
    let receives = fixture.io.borrow().receives;
    fixture.io.borrow_mut().peer = None;
    assert!(matches!(
        Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider),
        Poll::Ready(Err(Failure::Endpoint))
    ));
    assert_eq!(provider.calls, 0);
    let io = fixture.io.borrow();
    assert_eq!(io.receives, receives);
    assert_eq!(io.sends.len(), 2);
    assert!(io.dropped);
}

#[test]
fn changing_peer_during_replay_receive_suppresses_the_write() {
    let mut fixture = Fixture::connected();
    let mut issued = issue(&mut fixture);
    fixture.queue(challenge(), ENDPOINT);
    fixture.io.borrow_mut().peer_after_receive = Some(WRONG_PORT);
    assert_eq!(
        Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT),
        Err(Failure::Endpoint)
    );
    assert_eq!(fixture.io.borrow().sends.len(), 3);
    assert!(fixture.io.borrow().dropped);
}

#[test]
#[ignore = "coordinator only, opens IPv4 loopback sockets"]
fn adopted_ipv4_socket_sends_hello_from_the_original_port() {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    server
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let endpoint = server.local_addr().unwrap();
    let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    client.connect(endpoint).unwrap();
    let local = client.local_addr().unwrap();
    let mut exchange = UdpOpening::adopt_connected(
        opening(&Time::default(), endpoint),
        ATTEMPT,
        endpoint,
        client,
    )
    .unwrap();
    assert_eq!(exchange.local_addr(), Ok(local));
    assert!(exchange.poll(ATTEMPT, endpoint).is_pending());
    let mut bytes = [0; 64];
    assert_eq!(server.recv_from(&mut bytes).unwrap(), (34, local));
    assert_eq!(bytes[17], 0);
    assert_eq!(bytes[22..26], NONCE);
}
