use super::*;
use p256::ecdsa::{signature::Signer, SigningKey};

#[path = "agreement_tests.rs"]
mod agreement;

#[test]
fn os_provider_and_independent_draws() {
    let mut provider = OsDisposable;
    assert!(provider.fresh().is_some());
    let generate = || draw_public(|out| getrandom::getrandom(out).ok()).expect("OS entropy");
    let (first, first_alpha) = generate();
    let (second, second_alpha) = generate();
    assert!(VerifyingKey::from_encoded_point(&first).is_ok());
    assert!(VerifyingKey::from_encoded_point(&second).is_ok());
    assert!(first != second);
    assert!(first_alpha != second_alpha);
}

#[test]
fn reject_invalid_scalars_then_draw_alpha_separately() {
    let mut sizes = Vec::new();
    let (point, alpha) = draw_public(|out| {
        sizes.push(out.len());
        out.fill(match sizes.len() {
            1 => 0,
            2 => 0xff,
            3 => 19,
            4 => 23,
            _ => panic!("unexpected draw"),
        });
        Some(())
    })
    .expect("third scalar is valid");
    assert_eq!(sizes, [32, 32, 32, 10]);
    assert!(point == signer(19).verifying_key().to_encoded_point(false));
    assert!(alpha == [23; 10]);
}

#[test]
fn bounded_rejection_and_no_retry_after_entropy_failure() {
    let mut calls = 0;
    assert!(draw_public(|out| {
        calls += 1;
        out.fill(0xff);
        Some(())
    })
    .is_none());
    assert_eq!(calls, MAX_DRAWS);

    for fail_at in [1, 2] {
        let mut calls = 0;
        assert!(draw_public(|out| {
            calls += 1;
            out.fill(17);
            (calls != fail_at).then_some(())
        })
        .is_none());
        assert_eq!(calls, fail_at);
    }
}

// Synthetic test scalars only. Generate both key encodings and signatures locally.
fn signer(byte: u8) -> SigningKey {
    SigningKey::from_bytes(&[byte; 32].into()).expect("fixture scalar")
}

fn omega(key: &SigningKey) -> Vec<u8> {
    let point = key.verifying_key().to_encoded_point(false);
    let mut der = vec![0x30, 0, 3, 2, 7, 0, 2, 1, 32];
    for field in point.as_bytes()[1..].as_chunks::<32>().0 {
        let first = field.iter().position(|&b| b != 0).unwrap_or(31);
        let pad = field[first] >= 128;
        der.extend([2, (32 - first) as u8 + u8::from(pad)]);
        if pad {
            der.push(0);
        }
        der.extend_from_slice(&field[first..]);
    }
    der[1] = (der.len() - 2) as u8;
    der
}

fn check(pin: Option<&[u8]>, omega: &[u8], license: &[u8], proof: &[u8]) -> Result<(), Error> {
    check_license_signature(
        pin,
        ServerReply::InitIvExpand2 {
            omega,
            license,
            proof,
        },
    )
}

#[test]
fn local_trust_inputs_require_canonical_points_before_opening() {
    let pin = omega(&signer(11));
    let root = curve25519_dalek::constants::ED25519_BASEPOINT_POINT
        .compress()
        .to_bytes();
    assert_eq!(validate_trust_inputs(&pin, &root), Ok(()));
    for invalid in [&[][..], &[1][..], &pin[..pin.len() - 1]] {
        assert_eq!(
            validate_trust_inputs(invalid, &root),
            Err(Error::InvalidKey)
        );
    }
    let mut identity = [0; 32];
    identity[0] = 1;
    for invalid in [[0; 32], identity, [0xff; 32]] {
        assert_eq!(
            validate_trust_inputs(&pin, &invalid),
            Err(Error::InvalidPoint)
        );
    }
}

#[test]
fn valid_signature_is_replayable_and_requires_an_independent_pin() {
    let key = signer(11);
    let wire = omega(&key);
    let pin = omega(&signer(11));
    let other = omega(&signer(12));
    let license = b"invented\x00binary\xfflicense";
    let signature: Signature = key.sign(license);
    let der = signature.to_der();
    let proof = der.as_bytes();

    for _ in 0..2 {
        assert_eq!(check(Some(&pin), &wire, license, proof), Ok(()));
    }
    assert_eq!(check(None, &wire, license, proof), Err(Error::MissingPin));
    for wrong in [&other[..], &[], &pin[..pin.len() - 1]] {
        assert_eq!(
            check(Some(wrong), &wire, license, proof),
            Err(Error::PinMismatch)
        );
    }
    assert_eq!(
        check(Some(&other), &other, license, proof),
        Err(Error::InvalidSignature)
    );
    assert_eq!(
        check_license_signature(Some(&pin), ServerReply::Legacy),
        Err(Error::Legacy)
    );
}

#[test]
fn fail_closed_on_modified_missing_or_non_der_fields() {
    let key = signer(13);
    let wire = omega(&key);
    let license = b"synthetic";
    let signature: Signature = key.sign(license);
    let der = signature.to_der();
    let proof = der.as_bytes();
    let verify = |bytes: &[u8]| check(Some(&wire), &wire, license, bytes);
    assert_eq!(verify(proof), Ok(()));
    assert_eq!(
        check(Some(&wire), &wire, b"Synthetic", proof),
        Err(Error::InvalidSignature)
    );
    assert_eq!(
        check(Some(&wire), &[], license, proof),
        Err(Error::InvalidKey)
    );
    for end in 0..proof.len() {
        assert_eq!(verify(&proof[..end]), Err(Error::InvalidSignature));
    }
    let mut changed = proof.to_vec();
    changed[proof.len() - 1] ^= 1;
    assert_eq!(verify(&changed), Err(Error::InvalidSignature));
    assert_eq!(verify(&signature.to_bytes()), Err(Error::InvalidSignature));
    let mut trailing = proof.to_vec();
    trailing.push(0);
    assert_eq!(verify(&trailing), Err(Error::InvalidSignature));
    let mut padded = proof.to_vec();
    padded.insert(4, 0);
    padded[1] += 1;
    padded[3] += 1;
    assert_eq!(verify(&padded), Err(Error::InvalidSignature));
    // DER INTEGER zero is syntactically legal but invalid as an ECDSA scalar.
    assert_eq!(
        verify(&[48, 6, 2, 1, 0, 2, 1, 1]),
        Err(Error::InvalidSignature)
    );
}

#[test]
fn license_limits_apply_even_with_a_matching_signature() {
    let key = signer(14);
    let wire = omega(&key);
    for len in [0, 1, MAX_LICENSE_BYTES, MAX_LICENSE_BYTES + 1] {
        let license = vec![91; len];
        let signature: Signature = key.sign(&license);
        let result = check(Some(&wire), &wire, &license, signature.to_der().as_bytes());
        if len == 1 || len == MAX_LICENSE_BYTES {
            assert_eq!(result, Ok(()));
        } else {
            assert_eq!(result, Err(Error::InvalidLicenseLength));
        }
    }
}

#[test]
fn reject_noncanonical_envelopes_even_if_the_pin_matches() {
    let key = signer(15);
    let der = omega(&key);
    let signature: Signature = key.sign(b"test");
    let reject = |bytes: &[u8]| {
        assert_eq!(
            check(Some(bytes), bytes, b"test", signature.to_der().as_bytes()),
            Err(Error::InvalidKey)
        );
    };
    assert!(parse_omega(&der).as_ref() == Some(key.verifying_key()));
    for end in 0..der.len() {
        reject(&der[..end]);
    }
    for index in 0..=10 {
        let mut changed = der.clone();
        changed[index] ^= 1;
        reject(&changed);
    }
    let mut trailing = der.clone();
    trailing.push(0);
    reject(&trailing);
    trailing[1] += 1;
    reject(&trailing);
    let mut long_form = der.clone();
    long_form.insert(1, 0x81);
    reject(&long_form);
    let mut extra_zero = der.clone();
    extra_zero.insert(11, 0);
    extra_zero[1] += 1;
    extra_zero[10] += 1;
    reject(&extra_zero);
    reject(key.verifying_key().to_encoded_point(false).as_bytes());
    // The origin is off curve. A maximum-width padded pair exceeds the field.
    reject(&[48, 13, 3, 2, 7, 0, 2, 1, 32, 2, 1, 0, 2, 1, 0]);
    let mut outside = vec![48, 77, 3, 2, 7, 0, 2, 1, 32];
    for _ in 0..2 {
        outside.extend([2, 33, 0]);
        outside.extend([0xff; 32]);
    }
    reject(&outside);
}

#[test]
fn integers_require_minimal_unsigned_magnitudes() {
    for bad in [&[2, 0][..], &[2, 1, 128], &[2, 2, 0, 127], &[2, 0x81, 1, 1]] {
        assert!(coordinate(bad).is_none());
    }
    let mut too_wide = vec![2, 33];
    too_wide.extend([1; 33]);
    assert!(coordinate(&too_wide).is_none());
    let (short, rest) = coordinate(&[2, 2, 0, 128, 99]).expect("required pad");
    assert!(short[..31].iter().all(|&b| b == 0));
    assert_eq!(short[31], 128);
    assert_eq!(rest, [99]);
    let mut padded = vec![2, 33, 0];
    padded.extend([128; 32]);
    let (full, rest) = coordinate(&padded).expect("full width");
    assert!(full[..] == [128; 32] && rest.is_empty());
}
