use super::*;
use std::{cell::Cell, num::NonZeroU64};
use ts6_peer_proof::OsDisposable;

#[cfg(windows)]
#[path = "tests/support/receipt.rs"]
pub(crate) mod receipt;
#[path = "tests/support/resolver.rs"]
mod resolver;
#[path = "tests/support/mod.rs"]
pub(crate) mod support;
use resolver::*;
use support::*;

#[path = "flow_tests.rs"]
mod flow_tests;

fn deframer() -> Deframer {
    Deframer::Passive(OpeningReceiver::new(FIRST_ID, KEY, NONCE))
}

#[test]
fn scope_requires_the_same_attempt_address_and_port_on_each_turn() {
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let endpoint = ([127, 0, 0, 1], 57001).into();
    let scope = Scope { attempt, endpoint };
    let sample = || ActiveSetup {
        attempt,
        endpoint,
        unix_seconds: NOW,
    };
    assert_eq!(scope.check(None), Err(Error::SetupExpiredOrChanged));
    assert_eq!(
        scope.check(Some(ActiveSetup {
            unix_seconds: NOW + 1,
            ..sample()
        })),
        Ok(())
    );
    let mut newer = sample();
    newer.attempt.epoch = attempt.epoch.saturating_add(1);
    assert_eq!(scope.check(Some(newer)), Err(Error::Init1(Failure::Stale)));
    for changed in [([127, 0, 0, 1], 57002), ([127, 0, 0, 2], 57001)] {
        let other = ActiveSetup {
            endpoint: changed.into(),
            ..sample()
        };
        assert_eq!(
            scope.check(Some(other)),
            Err(Error::Init1(Failure::Endpoint))
        );
    }
}

#[test]
fn bad_tag_gap_and_conflicting_copy_are_protocol_errors() {
    let [mut first, last] = frames();
    let mut started = deframer();
    assert!(matches!(started.receive(&first), Ok(None)));
    first[0] ^= 1;
    for result in [
        deframer().receive(&first),
        deframer().receive(&last),
        started.receive(&first),
    ] {
        assert_eq!(result.err(), Some(Failure::Protocol));
    }
}

#[test]
fn pre_key_ack_envelopes_leave_opening_fragments_and_pending_acks_intact() {
    let mut ack = [0; 14];
    ack[10] = 0x06;
    for malformed in [&ack[..12], &ack[..]] {
        assert_eq!(deframer().receive(malformed), Err(Failure::Protocol));
    }
    ack[10] = 0x46;
    assert_eq!(deframer().receive(&ack[..13]), Err(Failure::Protocol));

    let mut passive = deframer();
    let completed = Arc::new(OnceLock::new());
    let mut acknowledging = Deframer::Acknowledging {
        receiver: OpeningWithAcks::new(FIRST_ID, 7, 0x231, KEY, NONCE),
        pending: None,
        completed: Arc::clone(&completed),
    };
    for kind in [0x06, 0x86] {
        ack[10] = kind;
        for receiver in [&mut passive, &mut acknowledging] {
            assert_eq!(receiver.receive(&ack[..13]), Ok(None));
            assert!(receiver.take_ack().is_none());
        }
    }

    let [first, last] = frames();
    assert_eq!(acknowledging.receive(&first), Ok(None));
    assert_eq!(
        acknowledging.receive(&ack[..13]),
        Err(Failure::InvalidState)
    );
    assert!(valid_ack(&acknowledging.take_ack().unwrap(), 7, FIRST_ID));
    assert_eq!(acknowledging.receive(&ack[..13]), Ok(None));
    assert!(acknowledging.take_ack().is_none());
    assert!(completed.get().is_none());

    assert_eq!(passive.receive(&first), Ok(None));
    let command = passive.receive(&last).unwrap().unwrap();
    assert_eq!(acknowledging.receive(&last), Ok(Some(command)));
    assert!(valid_ack(&acknowledging.take_ack().unwrap(), 8, 0));
}

#[test]
fn signed_fragments_reach_agreement_in_memory() {
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let endpoint = ([127, 0, 0, 1], 57001).into();
    let time = Cell::new(0);
    let mut resolver = preview(attempt, endpoint, Time(&time));
    let mut opening = resolver
        .begin_init1(attempt.epoch, endpoint, &build(), NOW as u32, RANDOM)
        .expect("fixture preview");
    assert!(opening.outbound().expect("hello").is_some());
    assert!(opening
        .receive(attempt, endpoint, &cookie(RANDOM))
        .expect("cookie")
        .is_none());
    assert!(opening.outbound().expect("echo").is_some());
    let accepted = opening
        .receive(attempt, endpoint, &challenge())
        .expect("challenge")
        .expect("accepted");
    let mut puzzle = opening.into_puzzle(accepted).expect("puzzle");
    let Poll::Ready(Ok(solved)) = puzzle.poll(3) else {
        panic!("fixture puzzle");
    };
    let mut response = solved
        .into_response(attempt, endpoint, &mut OsDisposable)
        .expect("step 4");
    response.first(attempt, endpoint).expect("issued");

    let mut receiver = deframer();
    let [first, last] = frames();
    for _ in 0..2 {
        assert!(matches!(receiver.receive(&first), Ok(None)));
    }
    let command = receiver
        .receive(&last)
        .expect("last fragment")
        .expect("complete");
    assert!(matches!(receiver.receive(&last), Ok(None)));
    let candidate = derive_candidate(
        response,
        attempt,
        endpoint,
        &command,
        Some(&omega(PIN_SEED)),
        &point(7),
        || {
            Some(ActiveSetup {
                attempt,
                endpoint,
                unix_seconds: NOW,
            })
        },
    )
    .expect("signed expansion");
    let material = candidate
        .into_material(attempt, endpoint)
        .expect("live candidate");
    assert!(material.session_iv().iter().any(|&b| b != 0));
}

#[test]
fn opening_completion_survives_deframer_drop_only_after_the_last_new_frame() {
    for corrupt in [false, true] {
        let [first, mut last] = frames();
        let completed = Arc::new(OnceLock::new());
        let mut receiver = Deframer::Acknowledging {
            receiver: OpeningWithAcks::new(FIRST_ID, 7, 0x231, KEY, NONCE),
            pending: None,
            completed: Arc::clone(&completed),
        };
        for _ in 0..2 {
            assert!(matches!(receiver.receive(&first), Ok(None)));
            assert!(valid_ack(&receiver.take_ack().unwrap(), 7, FIRST_ID));
            assert!(completed.get().is_none());
        }
        if corrupt {
            last[0] ^= 1;
            assert_eq!(receiver.receive(&last).err(), Some(Failure::Protocol));
            assert!(receiver.take_ack().is_none());
            drop(receiver);
            assert!(completed.get().is_none());
        } else {
            assert!(matches!(receiver.receive(&last), Ok(Some(_))));
            assert!(valid_ack(&receiver.take_ack().unwrap(), 8, 0));
            drop(receiver);
            let next = completed.get().expect("final frame");
            let command = next.inbound_command;
            let ack = next.outbound_ack;
            assert_eq!((command.generation, command.packet_id), (1, 1));
            assert_eq!((ack.generation, ack.packet_id), (0, 9));
        }
    }
}

#[test]
fn acknowledgements_bind_both_ids_and_the_tag() {
    let mut receiver = OpeningWithAcks::new(FIRST_ID, u16::MAX, 0x231, KEY, NONCE);
    for (id, frame) in [u16::MAX, 0].into_iter().zip(frames()) {
        let (_, packet) = receiver.receive(&frame).expect("fixture");
        let mut ack = packet.as_bytes().to_vec();
        assert!(valid_ack(&ack, id, id));
        assert!(!valid_ack(&ack, id, id.wrapping_add(1)));
        assert!(!valid_ack(&ack, id.wrapping_add(1), id));
        ack[0] ^= 1;
        assert!(!valid_ack(&ack, id, id));
    }
}
