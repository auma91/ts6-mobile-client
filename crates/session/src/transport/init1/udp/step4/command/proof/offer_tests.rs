use super::tests::handoff;
use super::*;
use crate::transport::init1::udp::tests::{
    FakeSocket, Fixture, Time, ATTEMPT, DEADLINE, ENDPOINT, WRONG_PORT,
};

fn clientek() -> Vec<u8> {
    let mut packet = vec![0xab; MIN_PACKET];
    packet[8..13].copy_from_slice(&CLIENTEK_HEADER);
    packet
}

fn activated() -> Option<(Attempt, SocketAddr)> {
    Some((ATTEMPT, ENDPOINT))
}

fn approve(attempt: Attempt, endpoint: SocketAddr) -> bool {
    assert_eq!((attempt, endpoint), (ATTEMPT, ENDPOINT));
    true
}

type Active = Option<Proof<Time, FakeSocket, fn() -> Option<(Attempt, SocketAddr)>>>;

fn start(fixture: &mut Fixture) -> Active {
    Some(Proof::new(handoff(fixture), clientek(), activated as fn() -> _).unwrap())
}

#[test]
fn returns_original_socket_on_send_and_leaves_later_input_queued() {
    for mut fixture in [Fixture::new(), Fixture::connected()] {
        let mut active = start(&mut fixture);
        let before = fixture.io.borrow().receives;
        let mut approvals = 0;
        let Poll::Ready(Ok(held)) = Proof::poll_sent(&mut active, |attempt, endpoint| {
            approvals += 1;
            if approvals == 4 {
                assert_eq!(fixture.io.borrow().sends[3..], [(clientek(), ENDPOINT)]);
                fixture.queue(vec![42], ENDPOINT);
            }
            approve(attempt, endpoint)
        }) else {
            panic!("expected immediate handoff");
        };
        assert_eq!(approvals, 4);
        {
            let io = fixture.io.borrow();
            assert_eq!(io.receives, before + 1);
            assert_eq!(io.incoming.len(), 1);
            assert!(!io.dropped);
        }
        assert!(matches!(
            Proof::poll_sent(&mut active, approve),
            Poll::Ready(Err(Failure::InvalidState))
        ));
        let mut held = Some(held);
        assert_eq!(
            CommandSocket::check_live(&mut held, ATTEMPT, ENDPOINT),
            Ok(())
        );
        fixture.time.0.set(DEADLINE);
        assert_eq!(
            CommandSocket::check_live(&mut held, ATTEMPT, ENDPOINT),
            Err(Failure::Timeout)
        );
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn revision_only_proof_cannot_yield_either_handoff() {
    for await_ack in [false, true] {
        let mut fixture = Fixture::clientek();
        let mut active = start(&mut fixture);
        let before = fixture.io.borrow().receives;
        let reject = |_, _| panic!("unexpected approval");
        let result = if await_ack {
            Proof::poll(&mut active, reject).map_ok(drop)
        } else {
            Proof::poll_sent(&mut active, reject).map_ok(drop)
        };
        assert_eq!(result, Poll::Ready(Err(Failure::InvalidState)));
        let io = fixture.io.borrow();
        assert_eq!(io.receives, before);
        assert_eq!(io.sends.len(), 3);
        assert!(io.dropped);
    }
}

#[test]
fn revision_only_completion_closes_without_reading_an_ack_and_rechecks_consent() {
    for consent in [false, true] {
        let mut fixture = Fixture::clientek();
        let mut active = start(&mut fixture);
        let before = fixture.io.borrow().receives;
        let mut approvals = 0;
        let result = Proof::poll_disposable(&mut active, |attempt, endpoint| {
            approvals += 1;
            if approvals == 4 {
                let mut ack = vec![0; 13];
                ack[10] = ACK_TYPE;
                fixture.queue(ack, ENDPOINT);
            }
            approve(attempt, endpoint) && (consent || approvals < 5)
        });
        assert_eq!(
            result,
            Poll::Ready(if consent { Ok(()) } else { Err(Failure::Stale) })
        );
        assert_eq!(approvals, 5);
        let io = fixture.io.borrow();
        assert_eq!(io.receives, before + 1);
        assert_eq!(io.incoming.len(), 1);
        assert_eq!(io.sends[3..], [(clientek(), ENDPOINT)]);
        assert!(io.dropped);
    }
}

#[test]
fn blocked_offer_rechecks_the_queue_before_retrying_the_same_datagram() {
    let mut fixture = Fixture::connected();
    let mut active = start(&mut fixture);
    let before = fixture.io.borrow().receives;
    fixture
        .io
        .borrow_mut()
        .send_outcomes
        .push_back(Err(ErrorKind::WouldBlock.into()));
    assert!(Proof::poll_sent(&mut active, approve).is_pending());
    assert_eq!(fixture.io.borrow().sends[3..], [(clientek(), ENDPOINT)]);
    let Poll::Ready(Ok(_held)) = Proof::poll_sent(&mut active, approve) else {
        panic!("expected handoff after retry");
    };
    let io = fixture.io.borrow();
    assert_eq!(io.receives, before + 2);
    assert_eq!(
        io.sends[3..],
        [(clientek(), ENDPOINT), (clientek(), ENDPOINT)]
    );
}

#[test]
fn queued_input_prevents_initial_and_blocked_offers() {
    for blocked in [false, true] {
        for (source, expected) in [
            (ENDPOINT, Failure::Protocol),
            (WRONG_PORT, Failure::Endpoint),
        ] {
            let mut fixture = Fixture::new();
            let mut active = start(&mut fixture);
            if blocked {
                fixture
                    .io
                    .borrow_mut()
                    .send_outcomes
                    .push_back(Err(ErrorKind::WouldBlock.into()));
                assert!(Proof::poll_sent(&mut active, approve).is_pending());
            }
            fixture.queue(vec![42], source);
            assert!(matches!(
                Proof::poll_sent(&mut active, approve),
                Poll::Ready(Err(e)) if e == expected
            ));
            assert_eq!(fixture.io.borrow().sends.len(), 3 + usize::from(blocked));
            assert!(fixture.io.borrow().dropped);
        }
    }
}

#[test]
fn cannot_switch_modes_while_waiting_for_an_ack_or_after_ack_failure() {
    for fail_ack in [false, true] {
        let mut fixture = Fixture::connected();
        let mut active = start(&mut fixture);
        assert!(Proof::poll(&mut active, approve).is_pending());
        assert!(Proof::poll(&mut active, approve).is_pending());
        if fail_ack {
            fixture.queue(vec![42], ENDPOINT);
            assert!(matches!(
                Proof::poll(&mut active, approve),
                Poll::Ready(Err(Failure::Protocol))
            ));
        }
        let before = fixture.io.borrow().receives;
        assert!(matches!(
            Proof::poll_sent(&mut active, |_, _| panic!("unexpected approval")),
            Poll::Ready(Err(Failure::InvalidState))
        ));
        let io = fixture.io.borrow();
        assert_eq!(io.receives, before);
        assert_eq!(io.sends.len(), 4);
        assert!(io.dropped);
    }
}

#[test]
fn blocked_proof_can_be_cancelled_and_cannot_switch_modes() {
    for await_ack in [false, true] {
        for cancel in [false, true] {
            let mut fixture = Fixture::connected();
            let mut active = start(&mut fixture);
            fixture
                .io
                .borrow_mut()
                .send_outcomes
                .push_back(Err(ErrorKind::WouldBlock.into()));
            let pending = if await_ack {
                Proof::poll(&mut active, approve).is_pending()
            } else {
                Proof::poll_sent(&mut active, approve).is_pending()
            };
            assert!(pending);
            let before = fixture.io.borrow().receives;
            if cancel {
                drop(active);
            } else {
                let reject = |_, _| panic!("unexpected approval");
                let switched = if await_ack {
                    Proof::poll_sent(&mut active, reject).map_ok(drop)
                } else {
                    Proof::poll(&mut active, reject).map_ok(drop)
                };
                assert_eq!(switched, Poll::Ready(Err(Failure::InvalidState)));
            }
            let io = fixture.io.borrow();
            assert_eq!(io.receives, before);
            assert_eq!(io.sends.len(), 4);
            assert!(io.dropped);
        }
    }
}

#[test]
fn consent_and_activation_must_survive_each_io_boundary() {
    for stop in 1..=4 {
        for revoke_activation in [false, true] {
            let mut fixture = Fixture::connected();
            let held = handoff(&mut fixture);
            let before = fixture.io.borrow().receives;
            let mut samples = 0;
            let mut active = Some(
                Proof::new(held, clientek(), || {
                    samples += 1;
                    (!(revoke_activation && samples == stop)).then_some((ATTEMPT, ENDPOINT))
                })
                .unwrap(),
            );
            let mut approvals = 0;
            assert!(matches!(
                Proof::poll_sent(&mut active, |attempt, endpoint| {
                    approvals += 1;
                    approve(attempt, endpoint) && (revoke_activation || approvals != stop)
                }),
                Poll::Ready(Err(Failure::Stale))
            ));
            let io = fixture.io.borrow();
            assert_eq!(io.receives - before, usize::from(stop >= 2));
            assert_eq!(io.sends.len(), 3 + usize::from(stop == 4));
            assert!(io.dropped);
        }
    }
}

#[test]
fn deadline_and_peer_are_rechecked_after_send() {
    for expected in [Failure::Timeout, Failure::Endpoint] {
        let mut fixture = Fixture::connected();
        let mut active = start(&mut fixture);
        let mut approvals = 0;
        assert!(matches!(
            Proof::poll_sent(&mut active, |attempt, endpoint| {
                approvals += 1;
                if approvals == 4 {
                    match expected {
                        Failure::Timeout => fixture.time.0.set(DEADLINE),
                        Failure::Endpoint => fixture.io.borrow_mut().peer = Some(WRONG_PORT),
                        _ => unreachable!(),
                    }
                }
                approve(attempt, endpoint)
            }),
            Poll::Ready(Err(e)) if e == expected
        ));
        let io = fixture.io.borrow();
        assert_eq!(io.sends.len(), 4);
        assert!(io.dropped);
    }
}

#[test]
fn uncertain_send_is_terminal() {
    for outcome in [
        Ok(1),
        Err(ErrorKind::Interrupted.into()),
        Err(ErrorKind::ConnectionReset.into()),
    ] {
        let mut fixture = Fixture::connected();
        let mut active = start(&mut fixture);
        fixture.io.borrow_mut().send_outcomes.push_back(outcome);
        assert!(matches!(
            Proof::poll_sent(&mut active, approve),
            Poll::Ready(Err(Failure::Lost))
        ));
        assert!(matches!(
            Proof::poll_sent(&mut active, approve),
            Poll::Ready(Err(Failure::InvalidState))
        ));
        let io = fixture.io.borrow();
        assert_eq!(io.sends.len(), 4);
        assert!(io.dropped);
    }
}
