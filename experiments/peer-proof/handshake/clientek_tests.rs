use super::*;
use crate::{parse_omega, CandidateSession, DisposableClientEk, Signature, Verifier};

fn prepare(time: &Cell<u64>) -> (Response<Time<'_>>, DisposableClientEk) {
    DisposableClientEk::prepare(solved(time), attempt(), endpoint()).expect("fresh step 4")
}

#[test]
fn rejected_setup_never_requests_entropy() {
    for (active, destination, now, failure) in [
        (newer_attempt(), endpoint(), 0, Failure::Stale),
        (attempt(), other_endpoint(), 0, Failure::Endpoint),
        (attempt(), endpoint(), DEADLINE, Failure::Timeout),
    ] {
        let time = Cell::new(0);
        let challenge = solved(&time);
        time.set(now);
        let mut draws = 0;
        let result = DisposableClientEk::prepare_fixture(challenge, active, destination, |_| {
            draws += 1;
            None
        });
        assert_eq!(draws, 0);
        assert_eq!(result.err(), Some(Error::Init1(failure)));
    }
}

#[test]
fn original_deadline_takes_precedence_over_failed_key_or_alpha_draw() {
    for fail_at in [1, 2] {
        for (finish, expected) in [
            (DEADLINE - 1, Error::EntropyUnavailable),
            (DEADLINE, Error::Init1(Failure::Timeout)),
        ] {
            let time = Cell::new(0);
            let challenge = solved(&time);
            time.set(DEADLINE - 1);
            let mut draws = 0;
            let result =
                DisposableClientEk::prepare_fixture(challenge, attempt(), endpoint(), |out| {
                    draws += 1;
                    if draws == fail_at {
                        time.set(finish);
                        return None;
                    }
                    out.fill(13);
                    Some(())
                });
            assert_eq!(draws, fail_at);
            assert_eq!(result.err(), Some(expected));
        }
    }
}

fn candidate<'a>(
    response: Response<Time<'a>>,
    fixture: &Fixture,
    activation: impl FnMut() -> Option<ActiveSetup> + 'a,
) -> CandidateSession<'a> {
    derive_candidate(
        response,
        attempt(),
        endpoint(),
        command(fixture).as_bytes(),
        Some(&fixture.pin),
        &fixture.root,
        activation,
    )
    .expect("synthetic agreement")
}

// Independent bit stream decoder. Require exact padding, escapes and unused
// bits by comparing with the fixture encoder. Never print the command.
fn decode(field: &str) -> Vec<u8> {
    let mut result = Vec::new();
    let mut bits = 0u16;
    let mut count = 0;
    for digit in field.replace("\\/", "/").trim_end_matches('=').bytes() {
        let value = match digit {
            b'A'..=b'Z' => digit - b'A',
            b'a'..=b'z' => digit - b'a' + 26,
            b'0'..=b'9' => digit - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("invalid Base64 digit"),
        };
        bits = (bits << 6) | u16::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            result.push((bits >> count) as u8);
        }
    }
    assert!(escaped_base64(&result) == field);
    result
}

fn issue_fields<'a>(response: &'a mut Response<Time<'_>>) -> (&'a str, &'a str) {
    let (_, bytes) = response.first(attempt(), endpoint()).expect("issue");
    let marker = b"clientinitiv alpha=";
    let offset = bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("step 4 command");
    std::str::from_utf8(&bytes[offset + marker.len()..])
        .expect("ASCII step 4")
        .strip_suffix(" ot=1 ip=")
        .expect("command suffix")
        .split_once(" omega=")
        .expect("local omega")
}

fn issue(response: &mut Response<Time<'_>>) -> ([u8; 10], crate::VerifyingKey) {
    let (alpha, omega) = issue_fields(response);
    let alpha = decode(alpha);
    (
        alpha.as_slice().try_into().expect("alpha width"),
        parse_omega(&decode(omega)).expect("step 4 P-256 key"),
    )
}

fn level_fixture(time: &Cell<u64>, scalar: u16) -> (Response<Time<'_>>, DisposableClientEk) {
    DisposableClientEk::prepare_fixture(solved(time), attempt(), endpoint(), |out| {
        out.fill(0);
        if out.len() == 32 {
            out[30..].copy_from_slice(&scalar.to_be_bytes());
        }
        Some(())
    })
    .expect("synthetic step 4")
}

fn complete_level(
    response: &Response<Time<'_>>,
    key: DisposableClientEk,
    target: u8,
    expected: u64,
) -> DisposableClientEk {
    assert_eq!(key.fixture_offset(), None);
    let origin = response.origin();
    let mut work: crate::IdentityLevelWork = key.begin_identity_level(target).expect("target");
    for _ in 0..expected / 64 {
        assert!(work.poll(attempt(), endpoint(), &origin).is_pending());
    }
    let Poll::Ready(Ok(key)) = work.poll(attempt(), endpoint(), &origin) else {
        panic!("expected completion on this turn");
    };
    assert_eq!(key.fixture_offset(), Some(expected));
    assert!(matches!(
        work.poll(attempt(), endpoint(), &origin),
        Poll::Ready(Err(Error::Init1(Failure::InvalidState)))
    ));
    key
}

#[test]
fn first_offsets_match_independent_public_identity_vectors() {
    // Offline BigInt P-256 multiples of G, DER and standard Base64, then an
    // independent SHA-1 implementation and per-byte bit-string reversal.
    // 4G needs both sign pads. 43G needs a sign pad and a shortened Y.
    let time = Cell::new(0);
    for (scalar, offsets) in [
        (4, [0, 2, 5, 13, 13, 13, 53, 90, 90]),
        (12, [0, 2, 2, 9, 19, 77, 276, 518, 639]),
        (43, [0, 0, 3, 3, 6, 6, 6, 6, 6]),
        // Last trial of the first poll and first trial of the second.
        (152, [0, 1, 6, 11, 11, 11, 63, 376, 376]),
        (199, [0, 3, 4, 4, 64, 132, 207, 207, 207]),
    ] {
        for (target, offset) in offsets.into_iter().enumerate() {
            let (mut response, key) = level_fixture(&time, scalar);
            let (_, omega) = issue_fields(&mut response);
            if scalar == 4 {
                assert_eq!(
                    omega,
                    concat!(
                        "ME0DAgcAAgEgAiEA4lNKNTLQj7ugLd5lnuYr0AMf4tt4VZbvUJMCRGsDCFIC",
                        r"IQDg8VdaTGM8xxnf7l\/ahi12TvyWw\/MO4AVcQsI\/GE7Yxg=="
                    )
                );
            }
            let key = complete_level(&response, key, target as u8, offset);
            assert!(matches!(
                key.begin_identity_level(8),
                Err(Error::Init1(Failure::InvalidState))
            ));
        }
    }
}

#[test]
fn os_key_search_matches_issued_omega_and_preserves_proof_inspection() {
    use sha1::{Digest, Sha1};

    let time = Cell::new(0);
    let (mut response, key) = prepare(&time);
    let omega = issue_fields(&mut response).1.replace("\\/", "/");
    // Pick a reachable target for this random point without a probabilistic
    // test failure. The first byte alone covers all supported targets.
    let levels = (0..=128)
        .map(|offset| Sha1::digest(format!("{omega}{offset}"))[0].trailing_zeros() as u8)
        .collect::<Vec<_>>();
    let target = *levels.iter().max().expect("nonempty");
    let first = levels.iter().position(|&n| n == target).expect("reachable");
    let key = complete_level(&response, key, target, first as u64);
    let fixture = Fixture::signed(chain());
    let agreed = candidate(response, &fixture, || Some(live()));
    assert_eq!(key.inspect(agreed), Ok(()));
}

#[test]
fn cancellation_and_scope_mismatches_permanently_discard_pending_work() {
    let time = Cell::new(0);
    for (active, destination, failure) in [
        (newer_attempt(), endpoint(), Failure::Stale),
        (attempt(), other_endpoint(), Failure::Endpoint),
        (attempt(), endpoint(), Failure::InvalidState),
    ] {
        let (mut response, key) = level_fixture(&time, 4);
        let (mut repeated, _) = level_fixture(&time, 4);
        assert!(issue(&mut response) == issue(&mut repeated));
        let origin = response.origin();
        let mut work = key.begin_identity_level(8).expect("target");
        assert!(work.poll(attempt(), endpoint(), &origin).is_pending());
        let supplied = if failure == Failure::InvalidState {
            repeated.origin()
        } else {
            response.origin()
        };
        assert!(matches!(
            work.poll(active, destination, &supplied),
            Poll::Ready(Err(Error::Init1(reason))) if reason == failure
        ));
        assert!(matches!(
            work.poll(attempt(), endpoint(), &origin),
            Poll::Ready(Err(Error::Init1(Failure::InvalidState)))
        ));
    }

    for turns in [0, 1] {
        let (mut response, key) = level_fixture(&time, 4);
        issue(&mut response);
        let origin = response.origin();
        let mut work = key.begin_identity_level(8).expect("target");
        for _ in 0..turns {
            assert!(work.poll(attempt(), endpoint(), &origin).is_pending());
        }
        work.cancel();
        work.cancel();
        assert!(matches!(
            work.poll(attempt(), endpoint(), &origin),
            Poll::Ready(Err(Error::Init1(Failure::InvalidState)))
        ));
    }
}

#[test]
fn unsupported_targets_and_exhaustion_never_return_a_key() {
    let time = Cell::new(0);
    for target in [9, u8::MAX] {
        let (mut response, key) = level_fixture(&time, 4);
        issue(&mut response);
        assert!(matches!(
            key.begin_identity_level(target),
            Err(Error::Init1(Failure::InvalidState))
        ));
    }

    // Independent vector for 4243G has no level-8 hit in 0..2048.
    let (mut response, key) = level_fixture(&time, 4243);
    issue(&mut response);
    let origin = response.origin();
    let mut work = key.begin_identity_level(8).expect("target");
    for _ in 0..31 {
        assert!(work.poll(attempt(), endpoint(), &origin).is_pending());
    }
    for _ in 0..2 {
        assert!(matches!(
            work.poll(attempt(), endpoint(), &origin),
            Poll::Ready(Err(Error::Init1(Failure::InvalidState)))
        ));
    }
}

#[test]
fn identical_public_inputs_do_not_authorize_a_second_response() {
    let time = Cell::new(0);
    let fixture = Fixture::signed(chain());
    let repeated = || {
        DisposableClientEk::prepare_fixture(solved(&time), attempt(), endpoint(), |out| {
            out.fill(13);
            Some(())
        })
        .expect("synthetic repeat")
    };
    let (mut first, key) = repeated();
    let (mut second, _) = repeated();
    assert!(issue(&mut first) == issue(&mut second));
    let agreed = candidate(second, &fixture, || Some(live()));
    assert_eq!(
        key.inspect(agreed),
        Err(Error::Init1(Failure::InvalidState))
    );
}

#[test]
fn exact_wire_proof_verifies_with_issued_point_and_agreed_public_and_beta() {
    let time = Cell::new(0);
    let fixture = Fixture::signed(chain());
    let (mut response, key) = prepare(&time);
    let (alpha, verifier) = issue(&mut response);
    let (mut other, other_key) = prepare(&time);
    let (other_alpha, other_verifier) = issue(&mut other);
    assert!(alpha != other_alpha && verifier != other_verifier);
    let agreed = candidate(response, &fixture, || Some(live()));
    let mut inspected = false;
    key.inspect_fixture(agreed, |command, public| {
        inspected = true;
        assert!(command.len() <= 299);
        let (ek, proof) = std::str::from_utf8(command)
            .expect("ASCII command")
            .strip_prefix("clientek ek=")
            .expect("exact prefix")
            .split_once(" proof=")
            .expect("exact field order");
        let mut message = decode(ek);
        assert!(message.as_slice() == public);
        message.extend(fixture.beta);
        let der = decode(proof);
        let signature = Signature::from_der(&der).expect("ECDSA DER");
        assert!(signature.to_der().as_bytes() == der);
        assert!(verifier.verify(&message, &signature).is_ok());
        assert!(other_verifier.verify(&message, &signature).is_err());
        for index in [0, 31, 32, 85] {
            message[index] ^= 1;
            assert!(verifier.verify(&message, &signature).is_err());
            message[index] ^= 1;
        }
    })
    .expect("local inspection");
    assert!(inspected);
    let other = candidate(other, &fixture, || Some(live()));
    assert_eq!(other_key.inspect(other), Ok(()));
}

#[test]
fn reject_substituted_point_or_alpha_even_on_the_same_scope() {
    struct Substitute(Option<DisposablePublic>);
    impl DisposableProvider for Substitute {
        fn fresh(&mut self) -> Option<DisposablePublic> {
            self.0.take()
        }
    }

    let fixture = Fixture::signed(chain());
    let time = Cell::new(0);
    for change in 0..3 {
        let (mut response, key) = prepare(&time);
        let (mut alpha, verifier) = issue(&mut response);
        let point = verifier.to_encoded_point(false);
        let mut x: [u8; 32] = (*point.x().expect("x")).into();
        let mut y: [u8; 32] = (*point.y().expect("y")).into();
        match change {
            0 => x[0] ^= 1,
            1 => y[31] ^= 1,
            _ => alpha[9] ^= 1,
        }
        let mut fake = Substitute(Some(DisposablePublic::new(x, y, alpha)));
        let mut response = solved(&time)
            .into_response(attempt(), endpoint(), &mut fake)
            .expect("substituted public input");
        response.first(attempt(), endpoint()).expect("issue");
        let agreed = candidate(response, &fixture, || Some(live()));
        assert_eq!(
            key.inspect_fixture(agreed, |_, _| panic!("unexpected inspection")),
            Err(Error::Init1(Failure::InvalidState))
        );
    }
}

#[test]
fn cancellation_at_each_boundary_consumes_the_exchange() {
    let fixture = Fixture::signed(chain());
    let time = Cell::new(0);
    for cancel_at in 1..=4 {
        let (mut response, key) = prepare(&time);
        issue(&mut response);
        let checks = Cell::new(None);
        let agreed = candidate(response, &fixture, || {
            checks.set(checks.get().map(|n| n + 1));
            (checks.get() != Some(cancel_at)).then(live)
        });
        checks.set(Some(0));
        let mut inspected = false;
        let result = key.inspect_fixture(agreed, |_, _| inspected = true);
        assert_eq!(result, Err(Error::SetupExpiredOrChanged));
        assert_eq!(checks.get(), Some(cancel_at));
        assert_eq!(inspected, cancel_at == 4);
    }
}

#[test]
fn changes_during_signing_or_inspection_discard_the_result() {
    let fixture = Fixture::signed(chain());
    for (fail_at, expected) in [
        (1, Error::Init1(Failure::Stale)),
        (2, Error::Init1(Failure::Timeout)),
        (3, Error::Init1(Failure::Endpoint)),
        (4, Error::InvalidWindow),
    ] {
        let time = Cell::new(0);
        let (mut response, key) = prepare(&time);
        issue(&mut response);
        let checks = Cell::new(0);
        let armed = Cell::new(false);
        let agreed = candidate(response, &fixture, || {
            let mut sample = live();
            if armed.get() {
                checks.set(checks.get() + 1);
                if checks.get() == fail_at {
                    match fail_at {
                        1 => sample.attempt = newer_attempt(),
                        2 => time.set(DEADLINE),
                        3 => sample.endpoint = other_endpoint(),
                        _ => sample.unix_seconds = EPOCH + u64::from(END),
                    }
                }
            }
            Some(sample)
        });
        armed.set(true);
        let result = key.inspect_fixture(agreed, |_, _| assert_eq!(fail_at, 4));
        assert_eq!(result, Err(expected));
        assert_eq!(checks.get(), fail_at);
    }
}

#[test]
fn stage_binds_proof_and_ts6_self_to_the_original_candidate() {
    use sha2::{Digest, Sha256};

    // Independent P-256 and SHA-256 vectors for the two synthetic scalars.
    const ORIGINAL_UID: &str = "llCNhB9ZG5qAC/d20Og7XndDkSS9TDkhxCYTxsx2VFw=";
    const UNRELATED_UID: &str = "cMOGyShP0f0OrUVWaLzdX3uZ6aTA4Y8LJUDQl7+HVwA=";

    let fixture = Fixture::signed(chain());
    let time = Cell::new(0);
    let (mut response, key) = level_fixture(&time, 4);
    let (mut unrelated, _) = level_fixture(&time, 43);
    for (issued, uid) in [
        (&mut response, ORIGINAL_UID),
        (&mut unrelated, UNRELATED_UID),
    ] {
        let omega = issue_fields(issued).1.replace("\\/", "/");
        assert_eq!(
            escaped_base64(&Sha256::digest(omega)).replace("\\/", "/"),
            uid
        );
    }
    let key = complete_level(&response, key, 8, 90);
    let agreed = candidate(response, &fixture, || Some(live()));
    let (agreed, public, offset, ts6_self): (_, _, _, crate::Ts6Self) = key
        .stage_exchange(agreed, |command| {
            let text = std::str::from_utf8(command).expect("ASCII");
            let (ek, _) = text
                .strip_prefix("clientek ek=")
                .expect("clientek prefix")
                .split_once(" proof=")
                .expect("proof field");
            decode(ek)
        })
        .expect("local staging");
    assert_eq!(offset, 90);
    assert!(ts6_self.matches(ORIGINAL_UID));
    assert!(!ts6_self.matches(UNRELATED_UID));
    assert!(!ts6_self.matches(ORIGINAL_UID.trim_end_matches('=')));
    assert!(!ts6_self.matches(&ORIGINAL_UID.replace('/', "_")));
    assert!(!ts6_self.matches(&ORIGINAL_UID.replace('/', "\\/")));
    assert!(!ts6_self.matches(&ORIGINAL_UID.replace("w=", "x=")));
    agreed
        .with_material(attempt(), endpoint(), |material| {
            assert!(public == material.ephemeral_public());
        })
        .expect("same candidate");
}

#[test]
fn stage_discards_incomplete_or_withdrawn_work() {
    let fixture = Fixture::signed(chain());
    let time = Cell::new(0);
    let (mut response, key) = level_fixture(&time, 4);
    issue(&mut response);
    let agreed = candidate(response, &fixture, || Some(live()));
    assert!(matches!(
        key.stage_exchange(agreed, |_| panic!("no level work")),
        Err(Error::Init1(Failure::InvalidState))
    ));

    let valid = Cell::new(true);
    let (mut response, key) = level_fixture(&time, 4);
    issue(&mut response);
    let key = complete_level(&response, key, 0, 0);
    let agreed = candidate(response, &fixture, || valid.get().then(live));
    assert!(matches!(
        key.stage_exchange(agreed, |_| valid.set(false)),
        Err(Error::SetupExpiredOrChanged)
    ));
    assert!(!valid.get());
}
