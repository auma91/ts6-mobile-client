use super::*;
use crate::transport::{
    init1::udp::tests::{FakeSocket, Fixture, ATTEMPT, DEADLINE, ENDPOINT, WRONG_PORT},
    PeerFingerprint,
};
use std::num::NonZeroU64;

const END: Duration = Duration::from_millis(DEADLINE);
const LOCAL: SocketAddr = SocketAddr::new(ENDPOINT.ip(), 40000);
const ACK: [u8; 15] = [1, 2, 3, 4, 5, 6, 7, 8, 0, 1, 0, 0, 6, 2, 3];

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

#[test]
fn checks_each_side_of_io_and_retires_on_withdrawal_or_changed_peer() {
    for case in 0..5 {
        let mut fixture = Fixture::connected();
        let (mut active, clock, mut live) = connected(&mut fixture);
        let mut calls = 0;
        let cutoff = if case == 0 { Duration::ZERO } else { END };
        let result = Link::checked(
            &mut active,
            cutoff,
            || {
                calls += 1;
                match (case, calls) {
                    (1, 1) | (2, 2) => return Err(ErrorKind::PermissionDenied.into()),
                    (3, 2) => live.token = peer().token,
                    (4, 2) => fixture.io.borrow_mut().peer = Some(WRONG_PORT),
                    _ => {}
                }
                Ok((live, clock.elapsed()))
            },
            |link| link.send(&ACK),
        );
        assert!(result.is_err());
        assert!(active.is_none());
        assert!(fixture.io.borrow().dropped);
        assert_eq!(fixture.io.borrow().sends.len(), 3 + usize::from(case >= 2));
    }
}

#[test]
fn completed_io_respects_the_original_setup_deadline() {
    for ack in [false, true] {
        for (cutoff, elapsed) in [(END / 2, END / 2), (Duration::MAX, END)] {
            let mut fixture = Fixture::connected();
            let (mut active, clock, live) = connected(&mut fixture);
            let command = [1, 2, 3, 4, 5, 6, 7, 8, 0, 31, 0x22, 1];
            fixture.queue(command.to_vec(), ENDPOINT);
            // Advance the fake link's elapsed time at syscall return, without
            // sleeping or changing the original deadline.
            let advanced = UdpSetupClock(Rc::new(Instant::now() - elapsed));
            let mut samples = 0;
            let result = Link::checked(
                &mut active,
                cutoff,
                || {
                    samples += 1;
                    let clock = if samples == 1 { &clock } else { &advanced };
                    Ok((live, clock.elapsed()))
                },
                |link| {
                    let result = if ack {
                        link.send(&ACK)
                    } else {
                        link.receive().map(|(n, _)| n)
                    };
                    link.held.clock = advanced.clone();
                    result
                },
            );
            assert_eq!(samples, 2);
            if elapsed == END {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
                assert!(active.is_none());
                assert!(fixture.io.borrow().dropped);
            } else {
                assert_eq!(result.unwrap(), if ack { ACK.len() } else { command.len() });
                assert!(active.is_some());
                assert!(!fixture.io.borrow().dropped);
            }
        }
    }
}

#[test]
fn quit_observes_expiry_after_read_or_ack_but_never_authorizes_more_io() {
    for ack in [false, true] {
        for (closing, withdrawn) in [(false, false), (true, false), (true, true)] {
            let mut fixture = Fixture::connected();
            let (mut active, clock, live) = connected(&mut fixture);
            if closing {
                Link::sample_quit(&mut active, Duration::MAX, || Ok((live, clock.elapsed())))
                    .unwrap();
            }
            let command = [1, 2, 3, 4, 5, 6, 7, 8, 0, 31, 0x22, 1];
            fixture.queue(command.to_vec(), ENDPOINT);
            // Advance the fake link's elapsed time at syscall return, without
            // sleeping or changing the original deadline.
            let expired = UdpSetupClock(Rc::new(Instant::now() - END));
            let mut samples = 0;
            let result = Link::checked(
                &mut active,
                Duration::MAX,
                || {
                    samples += 1;
                    match samples {
                        1 => Ok((live, clock.elapsed())),
                        _ if withdrawn => Err(ErrorKind::PermissionDenied.into()),
                        _ => Ok((live, expired.elapsed())),
                    }
                },
                |link| {
                    let result = if ack {
                        link.send(&ACK)
                    } else {
                        link.receive().map(|(n, _)| n)
                    };
                    link.held.clock = expired.clone();
                    result
                },
            );
            assert_eq!(samples, 2);
            if !closing || withdrawn {
                let expected = if withdrawn {
                    ErrorKind::PermissionDenied
                } else {
                    ErrorKind::TimedOut
                };
                assert_eq!(result.unwrap_err().kind(), expected);
            } else {
                assert_eq!(result.unwrap(), if ack { ACK.len() } else { command.len() });
                let sample = || Ok((live, expired.elapsed()));
                assert!(Link::sample_quit(&mut active, Duration::MAX, sample).unwrap() >= END);
                let next: io::Result<()> =
                    Link::checked(&mut active, Duration::MAX, sample, |_| {
                        panic!("I/O after session expiry")
                    });
                assert_eq!(next.unwrap_err().kind(), ErrorKind::TimedOut);
            }
            assert!(active.is_none());
            assert!(fixture.io.borrow().dropped);
        }
    }
}

fn terminal_sample(
    active: &mut Option<Link<FakeSocket>>,
    deadline: Duration,
    clock: &UdpSetupClock,
    live: LiveSetup,
) -> Duration {
    // Checked::sample reads the binding, rechecks the route, then reads the
    // binding again. Cancellation at any point would mask the denial.
    let mut calls = 0;
    let mut sample = || {
        calls += 1;
        Ok((live, clock.elapsed()))
    };
    let start = clock.elapsed();
    let before = Link::sample_quit(active, deadline, &mut sample).unwrap();
    let route = Link::sample_quit(active, deadline, &mut sample).unwrap();
    let now = Link::sample_quit(active, deadline, &mut sample).unwrap();
    assert!(start <= before && before <= route && route <= now && now <= clock.elapsed());
    assert_eq!(calls, 3);
    assert!(active.is_none());
    now
}

#[test]
fn quit_expiry_at_ack_precheck_requires_fresh_authority_for_terminal_observation() {
    for owner_timeout in [false, true] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, live) = connected(&mut fixture);
        let deadline = END / 2;
        Link::sample_quit(&mut active, deadline, || Ok((live, clock.elapsed()))).unwrap();
        let receives = fixture.io.borrow().receives;
        // Cross the cutoff between framing's last sample and ACK approval.
        let expired = UdpSetupClock(Rc::new(Instant::now() - deadline));
        active.as_mut().unwrap().held.clock = expired.clone();
        let result = Link::checked(
            &mut active,
            deadline,
            || {
                if owner_timeout {
                    return Err(ErrorKind::TimedOut.into());
                }
                Ok((live, expired.elapsed()))
            },
            |link| link.send(&ACK),
        );
        assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
        if owner_timeout {
            assert!(active.is_none());
            let retry = Link::sample_quit(&mut active, deadline, || {
                panic!("retired link sampled authority")
            });
            assert_eq!(retry.unwrap_err().kind(), ErrorKind::PermissionDenied);
        } else {
            assert!(terminal_sample(&mut active, deadline, &expired, live) >= deadline);
        }
        let io = fixture.io.borrow();
        assert!(io.dropped);
        assert_eq!((io.sends.len(), io.receives), (3, receives));
    }
}

#[test]
fn failed_send_at_quit_expiry_keeps_the_socket_error_and_prevents_more_io() {
    for kind in [ErrorKind::WouldBlock, ErrorKind::BrokenPipe] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, live) = connected(&mut fixture);
        let deadline = END / 2;
        Link::sample_quit(&mut active, deadline, || Ok((live, clock.elapsed()))).unwrap();
        let receives = fixture.io.borrow().receives;
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(kind.into()));

        let expired = UdpSetupClock(Rc::new(Instant::now() - deadline));
        let mut samples = 0;
        let result = Link::checked(
            &mut active,
            END,
            || {
                samples += 1;
                let clock = if samples == 1 { &clock } else { &expired };
                Ok((live, clock.elapsed()))
            },
            |link| {
                let result = link.send(&ACK);
                link.held.clock = expired.clone();
                result
            },
        );
        assert_eq!(samples, 2);
        assert_eq!(result.unwrap_err().kind(), kind);

        if kind == ErrorKind::WouldBlock {
            let sample = || Ok((live, expired.elapsed()));
            assert!(Link::sample_quit(&mut active, END, sample).unwrap() >= deadline);
            let next = Link::checked(&mut active, END, sample, |link| link.send(&ACK));
            assert_eq!(next.unwrap_err().kind(), ErrorKind::TimedOut);
        } else {
            assert!(terminal_sample(&mut active, deadline, &expired, live) >= deadline);
        }
        assert!(active.is_none());
        let io = fixture.io.borrow();
        assert!(io.dropped);
        assert_eq!((io.sends.len(), io.receives), (4, receives));
    }
}

#[test]
fn terminal_check_rejects_changed_deadline_authority_path_or_more_io() {
    enum Case {
        Deadline,
        Withdrawal,
        Token,
        Peer,
        Future,
        Send,
        Receive,
    }
    for case in [
        Case::Deadline,
        Case::Withdrawal,
        Case::Token,
        Case::Peer,
        Case::Future,
        Case::Send,
        Case::Receive,
    ] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, live) = connected(&mut fixture);
        let deadline = END / 2;
        Link::sample_quit(&mut active, deadline, || Ok((live, clock.elapsed()))).unwrap();
        let receives = fixture.io.borrow().receives;
        let expired = UdpSetupClock(Rc::new(Instant::now() - deadline));
        active.as_mut().unwrap().held.clock = expired.clone();
        let sample = || Ok((live, expired.elapsed()));
        let first = Link::checked(&mut active, deadline, sample, |link| link.send(&ACK));
        assert_eq!(first.unwrap_err().kind(), ErrorKind::TimedOut);
        assert!(Link::sample_quit(&mut active, deadline, sample).unwrap() >= deadline);
        let no_io = || -> io::Result<Sample> { panic!("expired link requested packet approval") };
        let error = match case {
            Case::Send => {
                Link::checked(&mut active, END, no_io, |link| link.send(&ACK)).unwrap_err()
            }
            Case::Receive => Link::checked(&mut active, END, no_io, Link::receive).unwrap_err(),
            Case::Deadline => Link::sample_quit(&mut active, END, sample).unwrap_err(),
            Case::Withdrawal => Link::sample_quit(&mut active, deadline, || {
                Err(ErrorKind::PermissionDenied.into())
            })
            .unwrap_err(),
            Case::Token => Link::sample_quit(&mut active, deadline, || {
                Ok((
                    LiveSetup {
                        token: peer().token,
                        ..live
                    },
                    expired.elapsed(),
                ))
            })
            .unwrap_err(),
            Case::Peer => Link::sample_quit(&mut active, deadline, || {
                fixture.io.borrow_mut().peer = Some(WRONG_PORT);
                sample()
            })
            .unwrap_err(),
            Case::Future => {
                Link::sample_quit(&mut active, deadline, || Ok((live, Duration::MAX))).unwrap_err()
            }
        };
        let expected = if matches!(case, Case::Send | Case::Receive) {
            ErrorKind::TimedOut
        } else {
            ErrorKind::PermissionDenied
        };
        assert_eq!(error.kind(), expected);
        assert!(active.is_none());
        let io = fixture.io.borrow();
        assert!(io.dropped);
        assert_eq!((io.sends.len(), io.receives), (3, receives));
    }
}

#[test]
fn hard_ack_failure_before_quit_expiry_allows_only_fresh_terminal_checks() {
    enum Case {
        Observe,
        Withdraw,
        Send,
        Receive,
        NotClosing,
    }
    for case in [
        Case::Observe,
        Case::Withdraw,
        Case::Send,
        Case::Receive,
        Case::NotClosing,
    ] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, live) = connected(&mut fixture);
        let sample = || Ok((live, clock.elapsed()));
        let deadline = END / 2;
        if !matches!(case, Case::NotClosing) {
            Link::sample_quit(&mut active, deadline, sample).unwrap();
        }
        let receives = fixture.io.borrow().receives;
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(ErrorKind::BrokenPipe.into()));
        let result = Link::checked(&mut active, deadline, sample, |link| link.send(&ACK));
        assert_eq!(result.unwrap_err().kind(), ErrorKind::BrokenPipe);
        assert!(clock.elapsed() < deadline);

        let no_io = || -> io::Result<Sample> { panic!("failed ACK requested packet approval") };
        match case {
            Case::Observe => {
                assert!(terminal_sample(&mut active, deadline, &clock, live) < deadline);
            }
            Case::Withdraw => {
                Link::sample_quit(&mut active, deadline, sample).unwrap();
                let withdrawn = Link::sample_quit(&mut active, deadline, || {
                    Err(ErrorKind::PermissionDenied.into())
                });
                assert_eq!(withdrawn.unwrap_err().kind(), ErrorKind::PermissionDenied);
            }
            Case::Send => {
                let send = Link::checked(&mut active, END, no_io, |link| link.send(&ACK));
                assert_eq!(send.unwrap_err().kind(), ErrorKind::PermissionDenied);
            }
            Case::Receive => {
                let receive = Link::checked(&mut active, END, no_io, Link::receive);
                assert_eq!(receive.unwrap_err().kind(), ErrorKind::PermissionDenied);
            }
            Case::NotClosing => {}
        }
        assert!(active.is_none());
        let io = fixture.io.borrow();
        assert!(io.dropped);
        assert_eq!((io.sends.len(), io.receives), (4, receives));
    }
}

#[test]
fn shorter_operation_cutoff_cannot_supply_quit_expiry() {
    let mut fixture = Fixture::connected();
    let (mut active, clock, live) = connected(&mut fixture);
    let sample = || Ok((live, clock.elapsed()));
    Link::sample_quit(&mut active, END, sample).unwrap();
    let result = Link::checked(&mut active, Duration::ZERO, sample, |link| link.send(&ACK));
    assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
    assert!(active.is_none());
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn later_quit_samples_cannot_extend_the_io_cutoff() {
    let mut fixture = Fixture::connected();
    let (mut active, clock, live) = connected(&mut fixture);
    let sample = || Ok((live, clock.elapsed()));
    Link::sample_quit(&mut active, Duration::ZERO, sample).unwrap();
    Link::sample_quit(&mut active, END, sample).unwrap();
    let result = Link::checked(&mut active, END, sample, |link| link.send(&ACK));
    assert_eq!(result.unwrap_err().kind(), ErrorKind::TimedOut);
    assert_eq!(fixture.io.borrow().sends.len(), 3);
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn invalid_frames_and_revoked_reads_cannot_escape() {
    for (len, kind) in [(13, 0x22), (14, 6), (16, 6), (20, 8), (501, 0x32)] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, live) = connected(&mut fixture);
        let mut frame = vec![0; len];
        frame[12] = kind;
        let result = Link::checked(
            &mut active,
            END,
            || Ok((live, clock.elapsed())),
            |link| link.send(&frame),
        );
        assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
        assert_eq!(fixture.io.borrow().sends.len(), 3);
        assert!(fixture.io.borrow().dropped);
    }
    for (len, kind, revoked) in [
        (13, 6, true),
        (12, 6, true),
        (11, 6, true),
        (11, 0x22, true),
        (11, 0x32, true),
        (11, 7, false),
        (11, 7, true),
        (13, 0x46, false),
        (10, 6, false),
        (501, 6, false),
    ] {
        let mut fixture = Fixture::connected();
        let (mut active, clock, live) = connected(&mut fixture);
        let mut frame = vec![0; len];
        if len >= 11 {
            frame[10] = kind;
        }
        fixture.queue(frame, ENDPOINT);
        let next = [1, 2, 3, 4, 5, 6, 7, 8, 0, 31, 0x22, 1];
        fixture.queue(next.to_vec(), ENDPOINT);
        let receives = fixture.io.borrow().receives;
        let mut count = 0;
        let result = Link::checked(
            &mut active,
            END,
            || {
                count += 1;
                if revoked && count == 2 {
                    return Err(ErrorKind::PermissionDenied.into());
                }
                Ok((live, clock.elapsed()))
            },
            Link::receive,
        );
        let expected = if revoked {
            ErrorKind::PermissionDenied
        } else {
            ErrorKind::Interrupted
        };
        assert_eq!(result.unwrap_err().kind(), expected);
        assert_eq!(count, 2);
        assert_eq!(fixture.io.borrow().receives, receives + 1);
        assert_eq!(active.is_none(), revoked);
        assert_eq!(fixture.io.borrow().dropped, revoked);
        if !revoked {
            let received = Link::checked(
                &mut active,
                END,
                || Ok((live, clock.elapsed())),
                Link::receive,
            );
            assert_eq!(received.unwrap(), (next.len(), ENDPOINT));
        }
    }
}

#[test]
fn malformed_acks_and_empty_commands_reach_framing_without_losing_the_next_command() {
    let mut fixture = Fixture::connected();
    let (mut active, clock, live) = connected(&mut fixture);
    let short_ack = [0, 0, 0, 0, 0, 0, 0, 0, 0, 31, 6, 0];
    let empty_ack = &short_ack[..11];
    let long_ack = [0, 0, 0, 0, 0, 0, 0, 0, 0, 31, 6, 0, 0, 0];
    let command = [1, 2, 3, 4, 5, 6, 7, 8, 0, 31, 0x22, 1];
    let empty_command = &command[..11];
    let empty_boundary = [1, 2, 3, 4, 5, 6, 7, 8, 0, 31, 0x32];
    let frames: [&[u8]; 6] = [
        &long_ack,
        &short_ack,
        empty_ack,
        empty_command,
        &empty_boundary,
        &command,
    ];
    for frame in frames {
        fixture.queue(frame.to_vec(), ENDPOINT);
    }
    for frame in frames {
        let received = Link::checked(
            &mut active,
            END,
            || Ok((live, clock.elapsed())),
            Link::receive,
        );
        assert_eq!(received.unwrap(), (frame.len(), ENDPOINT));
        let buffer = &active.as_ref().unwrap().held.bound.buffer;
        assert_eq!(&buffer[..frame.len()], frame);
    }
    assert_eq!(fixture.io.borrow().sends.len(), 3);
}

#[test]
fn only_connected_complete_frames_reach_the_authenticated_owner() {
    let mut fixture = Fixture::connected();
    let (mut active, clock, live) = connected(&mut fixture);
    let sample = || Ok((live, clock.elapsed()));
    assert_eq!(
        Link::checked(&mut active, END, sample, |link| link.send(&ACK)).unwrap(),
        ACK.len()
    );
    assert_eq!(fixture.io.borrow().sends[3], (ACK.to_vec(), ENDPOINT));
    assert_eq!(
        Link::checked(&mut active, END, sample, Link::receive)
            .unwrap_err()
            .kind(),
        ErrorKind::WouldBlock
    );
    let frame = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0x22, 1];
    let mut changed_flags = frame;
    changed_flags[10] = 0x62;
    fixture.queue(changed_flags.to_vec(), ENDPOINT);
    fixture.queue(frame.to_vec(), ENDPOINT);
    for candidate in [changed_flags, frame] {
        assert_eq!(
            Link::checked(&mut active, END, sample, Link::receive).unwrap(),
            (candidate.len(), ENDPOINT)
        );
        assert_eq!(
            &active.as_ref().unwrap().held.bound.buffer[..candidate.len()],
            &candidate
        );
    }
    fixture.queue(frame.to_vec(), WRONG_PORT);
    assert_eq!(
        Link::checked(&mut active, END, sample, Link::receive)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidData
    );
    assert!(fixture.io.borrow().dropped);
}
