use super::*;
use crate::transport::init1::udp::tests::{
    challenge, cookie, issue, FakeSocket, Fixture, Time, ATTEMPT, DEADLINE, ENDPOINT, WRONG_PORT,
};
use std::io::ErrorKind;
use std::num::NonZeroU64;

struct Deframer<F>(F);

impl<F> InitialCommandDeframer for Deframer<F>
where
    F: FnMut(&[u8]) -> Result<Option<Vec<u8>>, Failure>,
{
    fn receive(&mut self, datagram: &[u8]) -> Result<Option<Vec<u8>>, Failure> {
        self.0(datagram)
    }
}

fn receiving<F>(
    fixture: &mut Fixture,
    deframe: F,
) -> Option<CommandReceive<Time, FakeSocket, Deframer<F>>>
where
    F: FnMut(&[u8]) -> Result<Option<Vec<u8>>, Failure>,
{
    Some(CommandReceive::new(issue(fixture).unwrap(), Deframer(deframe)).unwrap())
}

fn unexpected_callback(
    _: Response<Time>,
    _: Attempt,
    _: SocketAddr,
    _: &[u8],
) -> Result<(), Failure> {
    panic!("unexpected command handoff")
}

const FRAGMENT_ACK: [u8; 15] = [
    1, 2, 3, 4, 5, 6, 7, 8, 0x12, 0x34, 0x56, 0x78, 6, 0x91, 0xAB,
];
const FINAL_ACK: [u8; 15] = [
    8, 7, 6, 5, 4, 3, 2, 1, 0x12, 0x35, 0x56, 0x78, 6, 0xCD, 0xEF,
];

type AckDeframe = Result<(Option<Vec<u8>>, Option<[u8; 15]>), Failure>;

struct AckDeframer<F> {
    deframe: F,
    ack: Option<[u8; 15]>,
    takes: usize,
}

impl<F: FnMut(&[u8]) -> AckDeframe> InitialCommandDeframer for AckDeframer<F> {
    fn receive(&mut self, datagram: &[u8]) -> Result<Option<Vec<u8>>, Failure> {
        assert!(self.ack.is_none());
        let (command, ack) = (self.deframe)(datagram)?;
        self.ack = ack;
        Ok(command)
    }

    fn take_ack(&mut self) -> Option<[u8; 15]> {
        self.takes += 1;
        self.ack.take()
    }
}

fn receiving_ack<F>(
    fixture: &mut Fixture,
    deframe: F,
) -> Option<CommandReceive<Time, FakeSocket, AckDeframer<F>>>
where
    F: FnMut(&[u8]) -> AckDeframe,
{
    let deframer = AckDeframer {
        deframe,
        ack: None,
        takes: 0,
    };
    Some(CommandReceive::new(issue(fixture).unwrap(), deframer).unwrap())
}

#[test]
fn connected_peer_is_checked_again_after_deframing_and_during_handoff() {
    for change_before_ack in [false, true] {
        let mut fixture = Fixture::connected();
        let io = fixture.io.clone();
        let mut active = receiving_ack(&mut fixture, |_| {
            if change_before_ack {
                io.borrow_mut().peer = Some(WRONG_PORT);
            }
            Ok((Some(vec![42]), Some(FINAL_ACK)))
        });
        fixture.queue(challenge(), ENDPOINT);
        assert!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending()
        );
        assert_eq!(fixture.io.borrow().sends[2], fixture.io.borrow().sends[3]);
        fixture.queue(vec![1], ENDPOINT);
        if change_before_ack {
            assert!(matches!(
                CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
                Poll::Ready(Err(Failure::Endpoint))
            ));
            assert_eq!(fixture.io.borrow().sends.len(), 4);
        } else {
            let Poll::Ready(Ok((held, ()))) =
                CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, |_, _, _, _| Ok(()))
            else {
                panic!("expected handoff after connected ACK")
            };
            assert_eq!(fixture.io.borrow().sends[4], (FINAL_ACK.to_vec(), ENDPOINT));
            fixture.io.borrow_mut().peer = None;
            assert_eq!(
                CommandSocket::check_live(&mut Some(held), ATTEMPT, ENDPOINT),
                Err(Failure::Endpoint)
            );
        }
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn acknowledges_fragments_and_exact_retransmits_with_one_send_per_turn() {
    let mut fixture = Fixture::new();
    let mut active = receiving_ack(&mut fixture, |packet| match packet {
        [0] => Ok((None, None)),
        [1] => Ok((None, Some(FRAGMENT_ACK))),
        [2] => Ok((Some(vec![42]), Some(FINAL_ACK))),
        _ => panic!("unexpected datagram in deframer"),
    });
    fixture.queue(vec![2], WRONG_PORT);
    for _ in 0..6 {
        fixture.queue(vec![0], ENDPOINT);
    }
    fixture.queue(vec![1], ENDPOINT);
    fixture.queue(challenge(), ENDPOINT);
    fixture.queue(vec![1], ENDPOINT);
    fixture.queue(vec![2], ENDPOINT);
    fixture
        .io
        .borrow_mut()
        .send_outcomes
        .push_back(Err(ErrorKind::WouldBlock.into()));

    let before = fixture.io.borrow().receives;
    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    assert_eq!(fixture.io.borrow().receives - before, MAX_RECEIVES_PER_POLL);
    assert_eq!(active.as_ref().unwrap().deframer.takes, 7);
    assert_eq!(
        fixture.io.borrow().sends[3..],
        [(FRAGMENT_ACK.to_vec(), ENDPOINT)]
    );

    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    assert_eq!(active.as_ref().unwrap().deframer.takes, 7);
    assert_eq!(fixture.io.borrow().receives - before, MAX_RECEIVES_PER_POLL);
    assert_eq!(
        fixture.io.borrow().sends[4..],
        [(FRAGMENT_ACK.to_vec(), ENDPOINT)]
    );

    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    assert_eq!(active.as_ref().unwrap().deframer.takes, 7);
    assert_eq!(fixture.io.borrow().sends.len(), 6);
    assert_eq!(fixture.io.borrow().sends[5], fixture.io.borrow().sends[2]);

    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    assert_eq!(active.as_ref().unwrap().deframer.takes, 8);
    assert_eq!(
        fixture.io.borrow().sends[6..],
        [(FRAGMENT_ACK.to_vec(), ENDPOINT)]
    );

    let result = CommandReceive::poll(
        &mut active,
        ATTEMPT,
        ENDPOINT,
        |_, attempt, source, bytes| {
            assert_eq!((attempt, source, bytes), (ATTEMPT, ENDPOINT, &[42][..]));
            assert_eq!(
                fixture.io.borrow().sends[7..],
                [(FINAL_ACK.to_vec(), ENDPOINT)]
            );
            Ok(())
        },
    );
    assert!(matches!(result, Poll::Ready(Ok(_))));
}

#[test]
fn retries_the_same_ack_before_reading_or_delivering_the_command() {
    let mut fixture = Fixture::new();
    let mut active = receiving_ack(&mut fixture, |packet| {
        assert_eq!(packet, [1]);
        Ok((Some(vec![42]), Some(FINAL_ACK)))
    });
    fixture.queue(vec![1], ENDPOINT);
    fixture.queue(challenge(), ENDPOINT);
    fixture.io.borrow_mut().send_outcomes.extend([
        Err(ErrorKind::WouldBlock.into()),
        Err(ErrorKind::Interrupted.into()),
    ]);
    let before = fixture.io.borrow().receives;

    for attempts in 1..=2 {
        assert!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending()
        );
        let io = fixture.io.borrow();
        assert_eq!(
            io.sends[3..],
            vec![(FINAL_ACK.to_vec(), ENDPOINT); attempts]
        );
        assert_eq!(io.receives, before + 1);
        assert_eq!(active.as_ref().unwrap().deframer.takes, 1);
    }
    let result = CommandReceive::poll(
        &mut active,
        ATTEMPT,
        ENDPOINT,
        |_, attempt, source, bytes| {
            assert_eq!((attempt, source, bytes), (ATTEMPT, ENDPOINT, &[42][..]));
            let io = fixture.io.borrow();
            assert_eq!(io.sends[3..], vec![(FINAL_ACK.to_vec(), ENDPOINT); 3]);
            assert_eq!(io.receives, before + 1);
            assert_eq!(io.incoming.len(), 1);
            Ok(())
        },
    );
    assert!(matches!(result, Poll::Ready(Ok(_))));
}

#[test]
fn rejects_non_ack_types_and_invalid_commands_before_sending() {
    for (packet_type, command) in [(2, None), (7, None), (0x86, None), (6, Some(vec![]))] {
        let mut fixture = Fixture::new();
        let mut ack = FINAL_ACK;
        ack[12] = packet_type;
        let mut command = command;
        let mut active = receiving_ack(&mut fixture, |_| Ok((command.take(), Some(ack))));
        fixture.queue(vec![1], ENDPOINT);

        assert!(matches!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
            Poll::Ready(Err(Failure::Protocol))
        ));
        assert_eq!(fixture.io.borrow().sends.len(), 3);
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn partial_ack_send_or_io_failure_closes_without_handoff() {
    for outcome in [Ok(14), Err(ErrorKind::ConnectionReset.into())] {
        let mut fixture = Fixture::new();
        let mut active = receiving_ack(&mut fixture, |_| Ok((Some(vec![42]), Some(FINAL_ACK))));
        fixture.queue(vec![1], ENDPOINT);
        fixture.io.borrow_mut().send_outcomes.push_back(outcome);

        assert!(matches!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
            Poll::Ready(Err(Failure::Lost))
        ));
        assert!(active.is_none());
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn stale_attempt_endpoint_change_expiry_and_cancel_drop_pending_ack() {
    for (attempt, endpoint, error) in [
        (
            Attempt {
                epoch: NonZeroU64::new(2).unwrap(),
                ..ATTEMPT
            },
            ENDPOINT,
            Some(Failure::Stale),
        ),
        (ATTEMPT, WRONG_PORT, Some(Failure::Endpoint)),
        (ATTEMPT, ENDPOINT, Some(Failure::Timeout)),
        (ATTEMPT, ENDPOINT, None),
    ] {
        let mut fixture = Fixture::new();
        let mut active = receiving_ack(&mut fixture, |_| Ok((Some(vec![42]), Some(FINAL_ACK))));
        fixture.queue(vec![1], ENDPOINT);
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(ErrorKind::WouldBlock.into()));
        assert!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending()
        );
        let receives = fixture.io.borrow().receives;

        if let Some(error) = error {
            if error == Failure::Timeout {
                fixture.time.0.set(DEADLINE);
            }
            assert!(matches!(
                CommandReceive::poll(&mut active, attempt, endpoint, unexpected_callback),
                Poll::Ready(Err(actual)) if actual == error
            ));
            assert!(active.is_none());
        }
        drop(active);
        let io = fixture.io.borrow();
        assert_eq!(io.sends[3..], [(FINAL_ACK.to_vec(), ENDPOINT)]);
        assert_eq!(io.receives, receives);
        assert!(io.dropped);
    }
}

#[test]
fn expiry_during_ack_preparation_or_send_closes_without_handoff() {
    for during_send in [false, true] {
        let mut fixture = Fixture::new();
        let time = fixture.time.clone();
        let mut active = receiving_ack(&mut fixture, |_| {
            if !during_send {
                time.0.set(DEADLINE);
            }
            Ok((Some(vec![42]), Some(FINAL_ACK)))
        });
        fixture.queue(vec![1], ENDPOINT);
        if during_send {
            fixture.io.borrow_mut().advance_time_on_send = Some((time.clone(), DEADLINE));
        }

        assert!(matches!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
            Poll::Ready(Err(Failure::Timeout))
        ));
        let io = fixture.io.borrow();
        assert_eq!(io.sends.len(), 3 + usize::from(during_send));
        assert!(io.dropped);
    }
}

#[test]
fn filters_and_bounds_receives_then_replays_before_completing_the_command() {
    const COMMAND: &[u8] = concat!(
        "initivexpand2 l=AA== omega=AQ== proof=Ag== ",
        "beta=AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4vMDEyMzQ1",
    )
    .as_bytes();
    let mut fixture = Fixture::new();
    let mut partial = false;
    let mut active = receiving(&mut fixture, |packet| match packet {
        [1] if !partial => {
            partial = true;
            Ok(None)
        }
        [2, ..] if partial && packet.len() == MAX_COMMAND_DATAGRAM => Ok(Some(COMMAND.to_vec())),
        _ => panic!("unexpected datagram in deframer"),
    });
    let mut altered = challenge();
    *altered.last_mut().unwrap() ^= 1;
    fixture.queue(vec![1], WRONG_PORT);
    fixture.queue(vec![], ENDPOINT);
    fixture.queue(vec![0; MAX_COMMAND_DATAGRAM + 1], ENDPOINT);
    fixture.queue(INIT1_MAGIC.to_vec(), ENDPOINT);
    fixture.queue(altered, ENDPOINT);
    fixture.queue(cookie(), ENDPOINT);
    fixture.queue(vec![1], ENDPOINT);
    fixture
        .io
        .borrow_mut()
        .incoming
        .push_back(Err(ErrorKind::Interrupted.into()));
    fixture.queue(challenge(), ENDPOINT);
    fixture.queue(vec![2; MAX_COMMAND_DATAGRAM], ENDPOINT);
    fixture.queue(vec![3], ENDPOINT);

    let before = fixture.io.borrow().receives;
    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    assert_eq!(fixture.io.borrow().receives - before, MAX_RECEIVES_PER_POLL);
    assert_eq!(fixture.io.borrow().sends.len(), 3);
    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    assert_eq!(fixture.io.borrow().incoming.len(), 2);
    assert_eq!(fixture.io.borrow().sends[3], fixture.io.borrow().sends[2]);

    let Poll::Ready(Ok((held, expansion))) = CommandReceive::poll(
        &mut active,
        ATTEMPT,
        ENDPOINT,
        |response, attempt, source, bytes| {
            assert!(!fixture.io.borrow().dropped);
            assert_eq!((attempt, source, bytes), (ATTEMPT, ENDPOINT, COMMAND));
            response.into_expansion(attempt, source, bytes)
        },
    ) else {
        panic!("expected one complete command")
    };
    assert_eq!(expansion.inputs(ATTEMPT, ENDPOINT).unwrap().alpha, [3; 10]);
    assert_eq!(expansion.deadline_ms(), DEADLINE);
    assert_eq!(fixture.io.borrow().sends.len(), 4);
    assert_eq!(fixture.io.borrow().incoming.len(), 1);
    assert!(matches!(
        CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
        Poll::Ready(Err(Failure::InvalidState))
    ));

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

#[test]
fn unsent_replay_does_not_delay_a_later_command_or_send_again() {
    for transient in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut fixture = Fixture::new();
        let mut active = receiving(&mut fixture, |_| Ok(Some(vec![1; MAX_DEFRAMED_COMMAND])));
        fixture.queue(challenge(), ENDPOINT);
        fixture.queue(vec![1], ENDPOINT);
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(transient.into()));
        assert!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending()
        );
        let Poll::Ready(Ok((held, len))) =
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, |_, _, _, bytes| {
                Ok(bytes.len())
            })
        else {
            panic!("expected a command on the next turn")
        };
        assert_eq!(len, MAX_DEFRAMED_COMMAND);
        assert_eq!(fixture.io.borrow().sends.len(), 4);
        assert!(!fixture.io.borrow().dropped);
        drop(held);
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn invalid_deframer_outputs_and_errors_are_terminal() {
    for (outcome, expected) in [
        (Ok(Some(vec![])), Failure::Protocol),
        (
            Ok(Some(vec![0; MAX_DEFRAMED_COMMAND + 1])),
            Failure::Protocol,
        ),
        (Err(Failure::Lost), Failure::Lost),
    ] {
        let mut fixture = Fixture::new();
        let mut outcome = Some(outcome);
        let mut active = receiving(&mut fixture, |_| outcome.take().unwrap());
        fixture.queue(vec![1], ENDPOINT);
        assert!(matches!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
            Poll::Ready(Err(error)) if error == expected
        ));
        assert!(active.is_none());
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn scope_changes_and_cancellation_close_before_more_io() {
    let stale = Attempt {
        epoch: NonZeroU64::new(2).unwrap(),
        ..ATTEMPT
    };
    for (attempt, endpoint, expected) in [
        (stale, ENDPOINT, Failure::Stale),
        (ATTEMPT, WRONG_PORT, Failure::Endpoint),
    ] {
        let mut fixture = Fixture::new();
        let mut active = receiving(&mut fixture, |_| Ok(None));
        let receives = fixture.io.borrow().receives;
        assert!(matches!(
            CommandReceive::poll(&mut active, attempt, endpoint, unexpected_callback),
            Poll::Ready(Err(error)) if error == expected
        ));
        assert_eq!(fixture.io.borrow().receives, receives);
        assert!(fixture.io.borrow().dropped);

        let mut fixture = Fixture::new();
        let mut active = receiving(&mut fixture, |_| Ok(Some(vec![1])));
        fixture.queue(vec![1], ENDPOINT);
        let Poll::Ready(Ok((held, ()))) =
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, |_, _, _, _| Ok(()))
        else {
            panic!("expected socket ownership after the callback")
        };
        let mut held = Some(held);
        assert_eq!(
            CommandSocket::check_live(&mut held, attempt, endpoint),
            Err(expected)
        );
        assert!(fixture.io.borrow().dropped);
    }

    let mut fixture = Fixture::new();
    let mut active = receiving(&mut fixture, |_| Ok(None));
    assert!(CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback).is_pending());
    drop(active);
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn expiry_before_the_callback_suppresses_handoff() {
    for during_deframe in [false, true] {
        let mut fixture = Fixture::new();
        let time = fixture.time.clone();
        let mut active = receiving(&mut fixture, |_| {
            if during_deframe {
                time.0.set(DEADLINE);
            }
            Ok(Some(vec![1]))
        });
        if !during_deframe {
            time.0.set(DEADLINE - 5);
            time.1.set(1);
        }
        fixture.queue(vec![1], ENDPOINT);
        assert!(matches!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
            Poll::Ready(Err(Failure::Timeout))
        ));
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn callback_failure_or_expiry_closes_the_socket() {
    for (callback_result, expires, expected) in [
        (Err(Failure::Protocol), false, Failure::Protocol),
        (Ok(()), true, Failure::Timeout),
        (Err(Failure::Protocol), true, Failure::Timeout),
    ] {
        let mut fixture = Fixture::new();
        let mut active = receiving(&mut fixture, |_| Ok(Some(vec![1])));
        fixture.queue(vec![1], ENDPOINT);
        let result = CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, |_, _, _, _| {
            assert!(!fixture.io.borrow().dropped);
            if expires {
                fixture.time.0.set(DEADLINE);
            }
            callback_result
        });
        assert!(matches!(result, Poll::Ready(Err(error)) if error == expected));
        assert!(active.is_none());
        assert!(fixture.io.borrow().dropped);
    }
}

#[test]
fn expiry_during_receive_or_replay_send_is_terminal() {
    for during_send in [false, true] {
        let mut fixture = Fixture::new();
        let mut active = receiving(&mut fixture, |_| panic!("unexpected datagram in deframer"));
        fixture.queue(challenge(), ENDPOINT);
        fixture.queue(vec![1], ENDPOINT);
        let advance = Some((fixture.time.clone(), DEADLINE));
        if during_send {
            fixture.io.borrow_mut().advance_time_on_send = advance;
        } else {
            fixture.io.borrow_mut().advance_time_on_receive = advance;
        }
        assert!(matches!(
            CommandReceive::poll(&mut active, ATTEMPT, ENDPOINT, unexpected_callback),
            Poll::Ready(Err(Failure::Timeout))
        ));
        assert_eq!(
            fixture.io.borrow().sends.len(),
            3 + usize::from(during_send)
        );
        assert!(fixture.io.borrow().dropped);
    }
}
