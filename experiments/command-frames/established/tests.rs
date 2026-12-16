use super::*;
use crate::{CommandFrames, Direction, Position, BOUNDARY, CLIENT_PAYLOAD, MODERN_COMMAND};
use eax::aead::AeadInPlace;
use std::{
    cell::RefCell,
    collections::VecDeque,
    net::{Ipv6Addr, SocketAddrV6},
};

const START: Position = Position {
    generation: 7,
    packet_id: 65535,
};
const END: Duration = Duration::from_secs(5);
const BINDING: Binding = Binding {
    session: 9,
    epoch: 4,
    peer: SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 9987, 0, 1)),
};

fn frames() -> CommandsWithAcks {
    CommandsWithAcks::new(Zeroizing::new([42; 64]), 1, START, START, START, START)
}

fn server(pos: Position, kind: u8, payload: &[u8]) -> Vec<u8> {
    let frames = CommandFrames::new(Zeroizing::new([42; 64]), 1, START, START);
    let ty = if kind == 6 {
        PacketKind::Ack
    } else {
        PacketKind::Command
    };
    let (cipher, nonce) = frames.derive_for(Direction::FromServer, pos, ty);
    let [hi, lo] = pos.packet_id.to_be_bytes();
    let header = [hi, lo, kind];
    let mut body = payload.to_vec();
    let tag = cipher
        .encrypt_in_place_detached((&*nonce).into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

fn ack(pos: Position, id: u16) -> Vec<u8> {
    server(pos, 6, &id.to_be_bytes())
}

#[derive(Default)]
struct Wire {
    now: Duration,
    samples: VecDeque<Duration>,
    cancelled: bool,
    cancel_on_send: bool,
    expire_on_read: bool,
    expire_on_send: bool,
    live: Option<Binding>,
    reads: usize,
    input: VecDeque<(SocketAddr, Vec<u8>)>,
    writes: Vec<Vec<u8>>,
    results: VecDeque<io::Result<usize>>,
}

impl Wire {
    fn push(&mut self, packet: &[u8]) {
        self.input.push_back((BINDING.peer, packet.to_vec()));
    }

    fn block(&mut self) {
        self.results
            .push_back(Err(io::ErrorKind::WouldBlock.into()));
    }
}

impl Port for &RefCell<Wire> {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        let mut w = self.borrow_mut();
        if let Some(now) = w.samples.pop_front() {
            w.now = now;
        }
        (!w.cancelled).then_some((w.live.unwrap_or(BINDING), w.now))
    }

    fn recv_from(&mut self, buf: &mut [u8], _cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
        let mut w = self.borrow_mut();
        w.reads += 1;
        if w.expire_on_read {
            w.now = END;
        }
        let (source, bytes) = w.input.pop_front().ok_or(io::ErrorKind::WouldBlock)?;
        let len = bytes.len().min(buf.len());
        buf[..len].copy_from_slice(&bytes[..len]);
        Ok((len, source))
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, _cutoff: Duration) -> io::Result<usize> {
        assert_eq!(peer, BINDING.peer);
        let mut w = self.borrow_mut();
        w.writes.push(bytes.to_vec());
        if w.expire_on_send {
            w.now = END;
        }
        w.cancelled = w.cancel_on_send;
        w.results.pop_front().unwrap_or(Ok(bytes.len()))
    }
}

fn owner(wire: &RefCell<Wire>) -> Established<&RefCell<Wire>> {
    Established::new(frames(), BINDING, END, wire).unwrap()
}

fn progress(owner: &mut Established<&RefCell<Wire>>) {
    assert!(matches!(owner.step(BINDING), Ok(Step::Progress)));
}

#[test]
fn assignment_requires_a_delivered_response_and_live_binding() {
    for case in [
        "no response",
        "prefix",
        "blocked",
        "stale",
        "cancelled",
        "conflict",
    ] {
        let wire = RefCell::new(Wire::default());
        let mut driver = owner(&wire);
        assert_eq!(
            driver.submit(BINDING, b"clientinit"),
            Ok(Submission::Queued)
        );
        progress(&mut driver);
        if case != "no response" {
            let kind = if case == "prefix" {
                BOUNDARY
            } else {
                MODERN_COMMAND
            };
            wire.borrow_mut()
                .push(&server(START, kind, b"initserver aclid=1"));
            if case == "blocked" {
                wire.borrow_mut().block();
            }
            let step = driver.step_request(BINDING).unwrap();
            match case {
                "prefix" => assert!(matches!(step, Step::Progress)),
                "blocked" => assert!(matches!(step, Step::BlockedUntil(_))),
                _ => assert!(matches!(step, Step::Command(_))),
            }
        }
        let mut binding = BINDING;
        let mut slot = NonZeroU16::MIN;
        let expected = match case {
            "stale" => {
                binding.epoch += 1;
                Error::Stale
            }
            "cancelled" => {
                wire.borrow_mut().cancelled = true;
                Error::Cancelled
            }
            "conflict" => {
                slot = NonZeroU16::new(2).unwrap();
                Error::Stale
            }
            _ => Error::Unsettled,
        };
        let writes = wire.borrow().writes.len();
        assert_eq!(
            driver.confirm_client_id(binding, slot),
            Err(expected),
            "{case}"
        );
        assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
        assert_eq!(wire.borrow().writes.len(), writes);
    }
}

#[test]
fn assignment_survives_rollover_and_cannot_be_repeated_or_replaced() {
    for second in [7, 8] {
        let wire = RefCell::new(Wire::default());
        let frames = CommandsWithAcks::new([42; 64].into(), 0, START, START, START, START);
        let mut driver = Established::new(frames, BINDING, END, &wire).unwrap();
        assert_eq!(
            driver.submit(BINDING, b"clientinit"),
            Ok(Submission::Queued)
        );
        progress(&mut driver);
        wire.borrow_mut()
            .push(&server(START, MODERN_COMMAND, b"initserver aclid=7"));
        assert!(matches!(driver.step_request(BINDING), Ok(Step::Command(_))));
        driver
            .confirm_client_id(BINDING, NonZeroU16::new(7).unwrap())
            .unwrap();
        let next = START.successor().unwrap();
        wire.borrow_mut()
            .push(&server(next, MODERN_COMMAND, b"next"));
        assert!(matches!(driver.step_request(BINDING), Ok(Step::Command(_))));
        assert_eq!(&wire.borrow().writes[2][8..13], &[0, 0, 0, 7, 6]);
        assert_eq!(
            driver.confirm_client_id(BINDING, NonZeroU16::new(second).unwrap()),
            Err(Error::Unsettled)
        );
        assert_eq!(driver.at_boundary(BINDING), Err(Error::Closed));
    }
}

#[test]
fn strict_phase_rejects_prefix_until_all_fragments_have_been_written() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    assert_eq!(driver.at_boundary(BINDING), Ok(true));
    let command = [7; CLIENT_PAYLOAD + 1];
    assert_eq!(driver.submit(BINDING, &command), Ok(Submission::Queued));
    assert!(matches!(driver.step_request(BINDING), Ok(Step::Progress)));
    assert_eq!(driver.at_boundary(BINDING), Ok(false));
    wire.borrow_mut().push(&ack(START, START.packet_id));
    assert!(matches!(
        driver.step_request(BINDING),
        Ok(Step::Receipt {
            batch_complete: false,
            ..
        })
    ));
    wire.borrow_mut().push(&server(START, BOUNDARY, b"initser"));
    assert!(matches!(
        driver.step_request(BINDING),
        Err(Error::PrematureResponse)
    ));
    assert_eq!(wire.borrow().writes.len(), 1);
    assert_eq!(driver.at_boundary(BINDING), Err(Error::Closed));
}

#[test]
fn unfinished_input_prevents_a_new_phase_even_after_the_ack_write() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    wire.borrow_mut().push(&server(START, BOUNDARY, b"initser"));
    progress(&mut driver);
    assert_eq!(driver.at_boundary(BINDING), Ok(false));
    wire.borrow_mut()
        .push(&server(START.successor().unwrap(), BOUNDARY, b"ver"));
    assert!(matches!(driver.step(BINDING), Ok(Step::Command(_))));
    assert_eq!(driver.at_boundary(BINDING), Ok(true));
}

#[test]
fn retires_only_authenticated_sent_fragments_and_retries_exact_survivors() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    assert_eq!(driver.submit(BINDING, b""), Ok(Submission::InvalidLength));
    let command = [7; CLIENT_PAYLOAD * 2 + 1];
    assert_eq!(driver.submit(BINDING, &command), Ok(Submission::Queued));
    assert_eq!(driver.submit(BINDING, b"other"), Ok(Submission::Busy));
    let mut reference = frames();
    let expected = reference.seal_command(&command).unwrap();
    for (i, packet) in expected.iter().enumerate() {
        progress(&mut driver);
        assert_eq!(wire.borrow().writes.len(), i + 1);
        assert_eq!(wire.borrow().writes[i], packet.as_bytes());
    }
    let middle = ack(START, 0);
    let last = ack(START.successor().unwrap(), 1);
    let mut forged = middle.clone();
    forged[0] ^= 1;
    let mut other = BINDING.peer;
    other.set_port(9988);
    wire.borrow_mut().input.push_back((other, middle.clone()));
    wire.borrow_mut().push(&forged);
    wire.borrow_mut().push(&last);
    wire.borrow_mut().push(&middle);
    wire.borrow_mut().push(&middle);
    for _ in 0..3 {
        progress(&mut driver);
    }
    assert!(matches!(
        driver.step(BINDING),
        Ok(Step::Receipt {
            packet_id: 0,
            batch_complete: false
        })
    ));
    progress(&mut driver);
    assert!(matches!(
        driver.step(BINDING),
        Ok(Step::IdleUntil(INTERVAL))
    ));
    wire.borrow_mut().now = INTERVAL;
    progress(&mut driver);
    assert_eq!(wire.borrow().writes[3], expected[0].as_bytes());
    // The ACK arriving mid-retry retires the tail before its turn.
    wire.borrow_mut().push(&last);
    assert!(matches!(
        driver.step(BINDING),
        Ok(Step::Receipt {
            packet_id: 1,
            batch_complete: false
        })
    ));
    wire.borrow_mut()
        .push(&ack(START.successor().unwrap().successor().unwrap(), 65535));
    assert!(matches!(
        driver.step(BINDING),
        Ok(Step::Receipt {
            packet_id: 65535,
            batch_complete: true
        })
    ));
    assert!(matches!(driver.step(BINDING), Ok(Step::IdleUntil(END))));
    assert_eq!(wire.borrow().writes.len(), 4);
    assert_eq!(driver.submit(BINDING, b"next"), Ok(Submission::Queued));
}

#[test]
fn never_reports_an_ack_for_an_unissued_target() {
    for blocked in [false, true] {
        let wire = RefCell::new(Wire::default());
        let mut driver = owner(&wire);
        driver.submit(BINDING, &[1; CLIENT_PAYLOAD + 1]).unwrap();
        if blocked {
            wire.borrow_mut().block();
        }
        progress(&mut driver);
        wire.borrow_mut()
            .push(&ack(START, if blocked { 65535 } else { 0 }));
        assert_eq!(driver.step(BINDING).err(), Some(Error::UnsentAck));
        assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
        assert_eq!(wire.borrow().writes.len(), 1);
    }
}

#[test]
fn unmatched_ack_cannot_match_on_replay_after_submission() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    let early = ack(START, 65535);
    wire.borrow_mut().push(&early);
    progress(&mut driver);
    driver.submit(BINDING, b"opaque").unwrap();
    progress(&mut driver);
    wire.borrow_mut().push(&early);
    progress(&mut driver);
    assert_eq!(driver.submit(BINDING, b"next"), Ok(Submission::Busy));
}

#[test]
fn checks_source_and_order_then_holds_delivery_until_exact_ack_is_issued() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    let first = server(START, BOUNDARY, b"error id=0 ");
    let last = server(START.successor().unwrap(), BOUNDARY, b"return_code=7");
    let other_scope = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 9987, 0, 2));
    wire.borrow_mut()
        .input
        .push_back((other_scope, first.clone()));
    wire.borrow_mut().push(&last);
    let mut oversized = server(START, MODERN_COMMAND, &[0; 489]);
    oversized.push(1);
    wire.borrow_mut().push(&oversized);
    wire.borrow_mut().push(&first);
    wire.borrow_mut().push(&first);
    wire.borrow_mut().push(&last);
    wire.borrow_mut().push(&last);
    for _ in 0..3 {
        progress(&mut driver);
    }
    assert!(wire.borrow().writes.is_empty());
    progress(&mut driver);
    progress(&mut driver);
    assert_eq!(wire.borrow().writes[0], wire.borrow().writes[1]);
    let mut reference = frames();
    assert_eq!(
        wire.borrow().writes[0],
        reference.receive(&first).unwrap().1.as_bytes()
    );
    wire.borrow_mut().block();
    for _ in 0..2 {
        assert!(matches!(
            driver.step(BINDING),
            Ok(Step::BlockedUntil(INTERVAL))
        ));
    }
    assert_eq!(driver.submit(BINDING, b"response"), Ok(Submission::Busy));
    assert_eq!(wire.borrow().reads, 6);
    assert_eq!(wire.borrow().writes.len(), 3);
    wire.borrow_mut().now = INTERVAL;
    let Step::Command(body) = driver.step(BINDING).unwrap() else {
        panic!("missing delivery")
    };
    assert_eq!(body.as_bytes(), b"error id=0 return_code=7");
    assert_eq!(wire.borrow().reads, 6);
    progress(&mut driver);
    let expected = reference.receive(&last).unwrap().1;
    assert_eq!(wire.borrow().writes.len(), 5);
    for sent in &wire.borrow().writes[2..] {
        assert_eq!(sent, expected.as_bytes());
    }
}

#[test]
fn command_backpressure_and_loss_share_a_finite_budget() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    driver.submit(BINDING, b"command").unwrap();
    wire.borrow_mut().block();
    for i in 0..3 {
        wire.borrow_mut().now = INTERVAL * i;
        progress(&mut driver);
        assert!(matches!(driver.step(BINDING), Ok(Step::IdleUntil(t)) if t == INTERVAL * (i+1)));
    }
    wire.borrow_mut().now = INTERVAL * 3;
    assert_eq!(driver.step(BINDING).err(), Some(Error::RetryLimit));
    assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
    let writes = &wire.borrow().writes;
    assert_eq!(writes.len(), 3);
    assert!(writes.iter().all(|p| p == &writes[0]));
}

#[test]
fn matched_ack_must_still_be_in_time_at_receipt_dispatch() {
    for dispatch_ms in [749, 750] {
        let wire = RefCell::new(Wire::default());
        let mut driver = owner(&wire);
        driver.submit(BINDING, b"command").unwrap();
        for ms in [0, 250, 500] {
            wire.borrow_mut().now = Duration::from_millis(ms);
            progress(&mut driver);
        }
        wire.borrow_mut().push(&ack(START, START.packet_id));
        wire.borrow_mut().samples = [749, 749, dispatch_ms].map(Duration::from_millis).into();
        let result = driver.step(BINDING);
        if dispatch_ms == 750 {
            assert_eq!(result.err(), Some(Error::RetryLimit));
            assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
        } else {
            assert!(matches!(
                result,
                Ok(Step::Receipt {
                    batch_complete: true,
                    ..
                })
            ));
            wire.borrow_mut().now = Duration::from_millis(750);
            assert!(matches!(driver.step(BINDING), Ok(Step::IdleUntil(END))));
        }
        assert_eq!(wire.borrow().writes.len(), 3);
    }
}

#[test]
fn blocked_retry_cannot_resend_a_retired_packet() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    driver.submit(BINDING, &[2; CLIENT_PAYLOAD + 1]).unwrap();
    progress(&mut driver);
    progress(&mut driver);
    wire.borrow_mut().now = INTERVAL;
    wire.borrow_mut().block();
    progress(&mut driver);
    wire.borrow_mut().push(&ack(START, 65535));
    assert!(matches!(
        driver.step(BINDING),
        Ok(Step::Receipt {
            packet_id: 65535,
            ..
        })
    ));
    wire.borrow_mut().now = INTERVAL * 2;
    progress(&mut driver);
    let writes = &wire.borrow().writes;
    assert_eq!(writes.len(), 4);
    assert_eq!(writes[2], writes[0]);
    assert_eq!(writes[3], writes[1]);
}

#[test]
fn blocked_reply_cannot_extend_the_final_receipt_window() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    driver.submit(BINDING, b"opaque").unwrap();
    for i in 0..3 {
        wire.borrow_mut().now = INTERVAL * i;
        progress(&mut driver);
    }
    wire.borrow_mut().now += INTERVAL / 2;
    wire.borrow_mut()
        .push(&server(START, MODERN_COMMAND, b"held"));
    wire.borrow_mut().block();
    assert!(matches!(driver.step(BINDING), Ok(Step::BlockedUntil(t)) if t == INTERVAL * 3));
    wire.borrow_mut().now = INTERVAL * 3;
    assert_eq!(driver.step(BINDING).err(), Some(Error::RetryLimit));
    assert_eq!(wire.borrow().writes.len(), 4);
}

#[test]
fn duplicate_reply_budget_is_finite_even_with_a_stationary_clock() {
    let wire = RefCell::new(Wire::default());
    let mut driver = owner(&wire);
    let packet = server(START, MODERN_COMMAND, b"once");
    wire.borrow_mut().push(&packet);
    assert!(matches!(driver.step(BINDING), Ok(Step::Command(_))));
    for _ in 0..2 * FRAGMENT_LIMIT {
        wire.borrow_mut().push(&packet);
        progress(&mut driver);
    }
    wire.borrow_mut().push(&packet);
    assert_eq!(driver.step(BINDING).err(), Some(Error::RetryLimit));
    assert_eq!(wire.borrow().writes.len(), 1 + 2 * FRAGMENT_LIMIT);
}

#[test]
fn cancellation_takes_priority_over_short_writes_and_send_errors_in_both_directions() {
    for reply in [true, false] {
        for cancel in [false, true] {
            for result in [Ok(1), Err(io::ErrorKind::BrokenPipe.into())] {
                let wire = RefCell::new(Wire {
                    cancel_on_send: cancel,
                    results: [result].into(),
                    ..Wire::default()
                });
                let mut driver = owner(&wire);
                if reply {
                    wire.borrow_mut()
                        .push(&server(START, MODERN_COMMAND, b"answer"));
                } else {
                    driver.submit(BINDING, b"command").unwrap();
                }
                let expected = if cancel { Error::Cancelled } else { Error::Io };
                assert_eq!(driver.step(BINDING).err(), Some(expected));
                assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
                assert_eq!(wire.borrow().writes.len(), 1);
            }
        }
    }
}

#[test]
fn expiry_or_cancellation_during_io_suppresses_delivery() {
    for (read, send, cancel) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let wire = RefCell::new(Wire {
            expire_on_read: read,
            expire_on_send: send,
            cancel_on_send: cancel,
            ..Wire::default()
        });
        let mut driver = owner(&wire);
        wire.borrow_mut()
            .push(&server(START, MODERN_COMMAND, b"answer"));
        assert_eq!(
            driver.step(BINDING).err(),
            Some(if cancel {
                Error::Cancelled
            } else {
                Error::Expired
            })
        );
        assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
        assert_eq!(wire.borrow().writes.len(), usize::from(!read));
    }
}

#[test]
fn stale_calls_clock_rollback_and_expired_prefix_cannot_resume() {
    let mut other = BINDING.peer;
    other.set_port(9988);
    for stale in [
        Binding {
            session: 8,
            ..BINDING
        },
        Binding {
            epoch: 5,
            ..BINDING
        },
        Binding {
            peer: other,
            ..BINDING
        },
    ] {
        let wire = RefCell::new(Wire::default());
        let mut driver = owner(&wire);
        assert_eq!(driver.submit(stale, b"x"), Err(Error::Stale));
        assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
        let mut driver = owner(&wire);
        driver.submit(BINDING, b"x").unwrap();
        wire.borrow_mut().live = Some(stale);
        assert_eq!(driver.step(BINDING).err(), Some(Error::Stale));
        assert_eq!(wire.borrow().reads, 0);
        assert!(wire.borrow().writes.is_empty());
    }
    for (now, error) in [
        (END, Error::Expired),
        (Duration::ZERO, Error::ClockReversed),
    ] {
        let wire = RefCell::new(Wire {
            now: INTERVAL,
            ..Wire::default()
        });
        let mut driver = owner(&wire);
        wire.borrow_mut().push(&server(START, BOUNDARY, b"prefix"));
        progress(&mut driver);
        wire.borrow_mut().now = now;
        assert_eq!(driver.step(BINDING).err(), Some(error));
        assert_eq!(driver.step(BINDING).err(), Some(Error::Closed));
        assert_eq!(wire.borrow().reads, 1);
    }
}
