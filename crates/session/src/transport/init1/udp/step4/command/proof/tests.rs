use super::*;
use crate::transport::init1::udp::step4::command::{CommandReceive, InitialCommandDeframer};
use crate::transport::init1::udp::tests::{
    issue, FakeSocket, Fixture, Time, ATTEMPT, DEADLINE, ENDPOINT, WRONG_PORT,
};
use std::num::NonZeroU64;

const ACK: Ack = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 6, 9, 10];

fn clientek() -> Vec<u8> {
    let mut packet = vec![0xab; 172];
    packet[8..13].copy_from_slice(&[0, 1, 0, 0, 0x22]);
    packet
}

pub(super) fn handoff(fixture: &mut Fixture) -> CommandSocket<Time, FakeSocket> {
    struct Complete;
    impl InitialCommandDeframer for Complete {
        fn receive(&mut self, bytes: &[u8]) -> Result<Option<Vec<u8>>, Failure> {
            Ok(Some(bytes.to_vec()))
        }
    }

    let mut receive = Some(CommandReceive::new(issue(fixture).unwrap(), Complete).unwrap());
    fixture.queue(vec![42], ENDPOINT);
    let Poll::Ready(Ok((held, ()))) =
        CommandReceive::poll(&mut receive, ATTEMPT, ENDPOINT, |_, _, _, _| Ok(()))
    else {
        panic!("expected command handoff");
    };
    held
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

fn fails(active: &mut Active, fixture: &Fixture, expected: Failure) {
    assert!(matches!(Proof::poll(active, approve), Poll::Ready(Err(e)) if e == expected));
    assert!(fixture.io.borrow().dropped);
    assert!(matches!(
        Proof::poll(active, approve),
        Poll::Ready(Err(Failure::InvalidState))
    ));
}

#[test]
fn accepts_only_the_single_disposable_command_envelope() {
    for len in [MIN_PACKET, MAX_PACKET] {
        let mut fixture = Fixture::new();
        let mut packet = clientek();
        packet.resize(len, 1);
        let mut active =
            Some(Proof::new(handoff(&mut fixture), packet.clone(), activated).unwrap());
        assert!(Proof::poll(&mut active, approve).is_pending());
        assert_eq!(fixture.io.borrow().sends[3..], [(packet, ENDPOINT)]);
    }
    let mut invalid = Vec::new();
    for len in [0, 13, MIN_PACKET - 1, MAX_PACKET + 1, 501] {
        let mut packet = clientek();
        packet.resize(len, 1);
        invalid.push(packet);
    }
    for i in 8..13 {
        let mut packet = clientek();
        packet[i] ^= 1;
        invalid.push(packet);
    }
    for flags in [0x02, 0x32, 0x62, 0xa2, 6] {
        let mut packet = clientek();
        packet[12] = flags;
        invalid.push(packet);
    }
    let mut magic = clientek();
    magic[..8].copy_from_slice(INIT1_MAGIC);
    invalid.push(magic);
    for packet in invalid {
        let mut fixture = Fixture::new();
        assert!(matches!(
            Proof::new(handoff(&mut fixture), packet, activated),
            Err(Failure::Protocol)
        ));
        assert!(fixture.io.borrow().dropped);
        assert_eq!(fixture.io.borrow().sends.len(), 3);
    }
}

#[test]
fn would_block_retains_one_packet_then_only_waits_for_one_untrusted_ack() {
    for mut fixture in [Fixture::connected(), Fixture::new()] {
        let mut active = start(&mut fixture);
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(ErrorKind::WouldBlock.into()));
        for _ in 0..5 {
            assert!(Proof::poll(&mut active, approve).is_pending());
        }
        assert_eq!(
            fixture.io.borrow().sends[3..],
            [(clientek(), ENDPOINT), (clientek(), ENDPOINT)]
        );
        fixture.queue(ACK.to_vec(), ENDPOINT);
        let Poll::Ready(Ok((held, ack))) = Proof::poll(&mut active, approve) else {
            panic!("expected ACK candidate");
        };
        assert_eq!(ack, ACK);
        assert!(matches!(
            Proof::poll(&mut active, approve),
            Poll::Ready(Err(Failure::InvalidState))
        ));
        assert_eq!(fixture.io.borrow().sends.len(), 5);
        let mut held = Some(held);
        assert_eq!(
            CommandSocket::check_live(&mut held, ATTEMPT, ENDPOINT),
            Ok(())
        );
        assert!(!fixture.io.borrow().dropped);
        fixture.time.0.set(DEADLINE);
        assert_eq!(
            CommandSocket::check_live(&mut held, ATTEMPT, ENDPOINT),
            Err(Failure::Timeout)
        );
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn stale_ack_before_any_offer_or_a_blocked_retry_is_terminal() {
    for blocked in [false, true] {
        let mut fixture = Fixture::connected();
        let mut active = start(&mut fixture);
        if blocked {
            fixture
                .io
                .borrow_mut()
                .send_outcomes
                .push_back(Err(ErrorKind::WouldBlock.into()));
            assert!(Proof::poll(&mut active, approve).is_pending());
        }
        fixture.queue(ACK.to_vec(), ENDPOINT);
        fails(&mut active, &fixture, Failure::Protocol);
        assert_eq!(fixture.io.borrow().sends.len(), 3 + usize::from(blocked));
    }
}

#[test]
fn changed_epoch_after_would_block_prevents_a_second_offer() {
    let mut fixture = Fixture::connected();
    let current = std::cell::Cell::new(ATTEMPT);
    let mut active = Some(
        Proof::new(handoff(&mut fixture), clientek(), || {
            Some((current.get(), ENDPOINT))
        })
        .unwrap(),
    );
    fixture
        .io
        .borrow_mut()
        .send_outcomes
        .push_back(Err(ErrorKind::WouldBlock.into()));
    assert!(Proof::poll(&mut active, approve).is_pending());
    let before = fixture.io.borrow().receives;
    current.set(Attempt {
        epoch: NonZeroU64::new(2).unwrap(),
        ..ATTEMPT
    });
    assert!(matches!(
        Proof::poll(&mut active, approve),
        Poll::Ready(Err(Failure::Stale))
    ));
    current.set(ATTEMPT);
    assert!(matches!(
        Proof::poll(&mut active, approve),
        Poll::Ready(Err(Failure::InvalidState))
    ));
    let io = fixture.io.borrow();
    assert_eq!(io.receives, before);
    assert_eq!(io.sends.len(), 4);
    assert!(io.dropped);
}

#[test]
fn rejects_wrong_source_truncation_malformed_or_ambiguous_ack() {
    let mut flagged = ACK;
    flagged[10] = 0x26;
    let mut command = ACK;
    command[10] = 2;
    let mut magic = ACK;
    magic[..8].copy_from_slice(INIT1_MAGIC);
    for (len, packet, source, extra, expected) in [
        (13, ACK, WRONG_PORT, false, Failure::Endpoint),
        (0, ACK, ENDPOINT, false, Failure::Protocol),
        (12, ACK, ENDPOINT, false, Failure::Protocol),
        (14, ACK, ENDPOINT, false, Failure::Protocol),
        (65_507, ACK, ENDPOINT, false, Failure::Protocol),
        (13, flagged, ENDPOINT, false, Failure::Protocol),
        (13, command, ENDPOINT, false, Failure::Protocol),
        (13, magic, ENDPOINT, false, Failure::Protocol),
        (13, ACK, ENDPOINT, true, Failure::Protocol),
    ] {
        let mut fixture = Fixture::new();
        let mut active = start(&mut fixture);
        assert!(Proof::poll(&mut active, approve).is_pending());
        let mut bytes = packet.to_vec();
        bytes.resize(len, 0);
        fixture.queue(bytes, source);
        if extra {
            fixture.queue(ACK.to_vec(), ENDPOINT);
        }
        fails(&mut active, &fixture, expected);
        assert_eq!(fixture.io.borrow().sends.len(), 4);
    }
}

#[test]
fn original_activation_and_proof_consent_must_survive_every_io_boundary() {
    // Before and after queue inspection, send, ACK receive and ambiguity check.
    for stop in 1..=8 {
        for revoke_activation in [false, true] {
            let mut fixture = Fixture::connected();
            let held = handoff(&mut fixture);
            let before = fixture.io.borrow().receives;
            let mut samples = 0;
            let activation = || {
                samples += 1;
                (!(revoke_activation && samples == stop)).then_some((ATTEMPT, ENDPOINT))
            };
            let mut active = Some(Proof::new(held, clientek(), activation).unwrap());
            let mut approvals = 0;
            let mut consent = |attempt, endpoint| {
                approvals += 1;
                approve(attempt, endpoint) && (revoke_activation || approvals != stop)
            };
            if stop > 4 {
                assert!(Proof::poll(&mut active, &mut consent).is_pending());
                fixture.queue(ACK.to_vec(), ENDPOINT);
            }
            assert!(matches!(
                Proof::poll(&mut active, consent),
                Poll::Ready(Err(Failure::Stale))
            ));
            assert!(matches!(
                Proof::poll(&mut active, approve),
                Poll::Ready(Err(Failure::InvalidState))
            ));
            let io = fixture.io.borrow();
            assert!(io.dropped);
            assert_eq!(io.sends.len(), 3 + usize::from(stop >= 4));
            assert_eq!(
                io.receives - before,
                usize::from(stop >= 2) + usize::from(stop >= 6) + usize::from(stop >= 8)
            );
        }
    }
}

#[test]
fn wrong_activation_scope_or_changed_connected_peer_cannot_send() {
    let other = NonZeroU64::new(2).unwrap();
    for (attempt, endpoint, expected) in [
        (
            Attempt {
                server: other,
                ..ATTEMPT
            },
            ENDPOINT,
            Failure::Stale,
        ),
        (
            Attempt {
                epoch: other,
                ..ATTEMPT
            },
            ENDPOINT,
            Failure::Stale,
        ),
        (ATTEMPT, WRONG_PORT, Failure::Endpoint),
    ] {
        let mut fixture = Fixture::new();
        let mut active = Some(
            Proof::new(handoff(&mut fixture), clientek(), || {
                Some((attempt, endpoint))
            })
            .unwrap(),
        );
        assert!(matches!(Proof::poll(&mut active, approve), Poll::Ready(Err(e)) if e == expected));
        assert!(fixture.io.borrow().dropped);
        assert_eq!(fixture.io.borrow().sends.len(), 3);
    }
    let mut fixture = Fixture::connected();
    let mut active = start(&mut fixture);
    let mut checks = 0;
    assert!(matches!(
        Proof::poll(&mut active, |_, _| {
            checks += 1;
            if checks == 3 {
                fixture.io.borrow_mut().peer = Some(WRONG_PORT);
            }
            true
        }),
        Poll::Ready(Err(Failure::Endpoint))
    ));
    assert_eq!(fixture.io.borrow().sends.len(), 3);
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn expiry_before_or_during_io_never_reopens_the_exchange() {
    for phase in 0..4 {
        let mut fixture = Fixture::connected();
        let mut active = start(&mut fixture);
        let advance = Some((fixture.time.clone(), DEADLINE));
        match phase {
            0 => fixture.time.0.set(DEADLINE),
            1 => fixture.io.borrow_mut().advance_time_on_receive = advance,
            2 => fixture.io.borrow_mut().advance_time_on_send = advance,
            _ => {
                assert!(Proof::poll(&mut active, approve).is_pending());
                fixture.queue(ACK.to_vec(), ENDPOINT);
                fixture.io.borrow_mut().advance_time_on_receive = advance;
            }
        }
        fails(&mut active, &fixture, Failure::Timeout);
        assert_eq!(fixture.io.borrow().sends.len(), 3 + usize::from(phase >= 2));
    }
}

#[test]
fn short_writes_interruptions_and_receive_errors_are_terminal() {
    for outcome in [
        Ok(1),
        Err(ErrorKind::Interrupted.into()),
        Err(ErrorKind::ConnectionReset.into()),
    ] {
        let mut fixture = Fixture::new();
        let mut active = start(&mut fixture);
        fixture.io.borrow_mut().send_outcomes.push_back(outcome);
        fails(&mut active, &fixture, Failure::Lost);
    }
    let mut fixture = Fixture::new();
    let mut active = start(&mut fixture);
    assert!(Proof::poll(&mut active, approve).is_pending());
    fixture
        .io
        .borrow_mut()
        .incoming
        .push_back(Err(ErrorKind::ConnectionReset.into()));
    fails(&mut active, &fixture, Failure::Lost);
}

#[test]
fn dropping_a_blocked_or_waiting_proof_cancels_the_original_socket() {
    for blocked in [false, true] {
        let mut fixture = Fixture::connected();
        let mut active = start(&mut fixture);
        if blocked {
            fixture
                .io
                .borrow_mut()
                .send_outcomes
                .push_back(Err(ErrorKind::WouldBlock.into()));
        }
        assert!(Proof::poll(&mut active, approve).is_pending());
        drop(active);
        assert!(fixture.io.borrow().dropped);
    }
}
