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

fn issue(response: &mut Response<Time<'_>>) -> ([u8; 10], crate::VerifyingKey) {
    let (_, bytes) = response.first(attempt(), endpoint()).expect("issue");
    let marker = b"clientinitiv alpha=";
    let offset = bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("step 4 command");
    let (alpha, omega) = std::str::from_utf8(&bytes[offset + marker.len()..])
        .expect("ASCII step 4")
        .strip_suffix(" ot=1 ip=")
        .expect("command suffix")
        .split_once(" omega=")
        .expect("local omega");
    let alpha = decode(alpha);
    (
        alpha.as_slice().try_into().expect("alpha width"),
        parse_omega(&decode(omega)).expect("step 4 P-256 key"),
    )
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
