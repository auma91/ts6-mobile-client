use super::*;
use crate::exchange::derive_with;
use curve25519_dalek::{
    constants::EIGHT_TORSION, edwards::EdwardsPoint, scalar::Scalar, traits::Identity,
};
use sha2::{Digest, Sha512};

#[path = "handshake/tests.rs"]
mod handshake;

const EPOCH: u64 = 0x50e2_2700;
const NOW: u64 = EPOCH + 0x2_0000;
const START: u32 = 0x1_0203;
const END: u32 = 0x2_0304;

fn point(n: u64) -> EdwardsPoint {
    EdwardsPoint::mul_base(&Scalar::from(n))
}

fn block(key: u64, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0];
    bytes.extend(point(key).compress().to_bytes());
    bytes.push(kind);
    bytes.extend(START.to_be_bytes());
    bytes.extend(END.to_be_bytes());
    bytes.extend(payload);
    bytes
}

fn chain_blocks() -> [(u64, Vec<u8>); 4] {
    [
        (3, 0, &b"\x01\x02\x03\x04A\0"[..]),
        (5, 2, b"\x05\x06\x07\x08\x09B\0"),
        (7, 8, &[3, 2, 2, 0, 255, 1, 42]),
        (11, 32, &[]),
    ]
    .map(|(key, kind, payload)| (key, block(key, kind, payload)))
}

fn chain() -> Vec<u8> {
    std::iter::once(1)
        .chain(chain_blocks().into_iter().flat_map(|(_, block)| block))
        .collect()
}

struct Fixture {
    root: [u8; 32],
    pin: Vec<u8>,
    wire: Vec<u8>,
    license: Vec<u8>,
    proof: Vec<u8>,
    alpha: [u8; 10],
    beta: [u8; 54],
}

impl Fixture {
    fn signed(license: Vec<u8>) -> Self {
        let key = signer(17);
        let signature: Signature = key.sign(&license);
        Self {
            root: point(2).compress().to_bytes(),
            pin: omega(&signer(17)),
            wire: omega(&key),
            license,
            proof: signature.to_der().as_bytes().to_vec(),
            alpha: std::array::from_fn(|i| i as u8),
            beta: std::array::from_fn(|i| i as u8 + 10),
        }
    }

    fn inputs(&self) -> ExchangeInputs<'_> {
        ExchangeInputs {
            pin: Some(&self.pin),
            authorized_root: &self.root,
            reply: ServerReply::InitIvExpand2 {
                omega: &self.wire,
                license: &self.license,
                proof: &self.proof,
            },
            alpha: &self.alpha,
            beta: &self.beta,
        }
    }
}

fn reject(inputs: ExchangeInputs<'_>, expected: Error) {
    let result = derive_with(inputs, || Some(NOW), |_| panic!("unexpected entropy draw"));
    assert_eq!(result.err(), Some(expected));
}

fn fixed_exchange(fixture: &Fixture) -> SessionMaterial {
    derive_with(
        fixture.inputs(),
        || Some(NOW),
        |out| {
            out.fill(0xa5);
            Some(())
        },
    )
    .expect("signed synthetic chain")
}

#[test]
fn signed_chain_matches_independent_server_agreement() {
    // Independent BigInt Edwards arithmetic and SHA-512, calculated offline.
    // Server scalar = 2 + sum(k * clamp(hash)) for k = 3, 5, 7, 11.
    // The server multiplied the client public point by that scalar.
    let expected_peer = [
        0x45, 0x9f, 0x5b, 0xbb, 0x7d, 0x40, 0x5a, 0xaa, 0x7b, 0x62, 0xcc, 0xc1, 0xce, 0x01, 0x28,
        0x01, 0x47, 0x41, 0x7c, 0xea, 0xdd, 0xc5, 0xb2, 0xb8, 0x39, 0x5f, 0x9e, 0x29, 0x24, 0x83,
        0xc2, 0x29,
    ];
    let expected_public = [
        0xdd, 0xc1, 0xaf, 0xe8, 0x2c, 0x64, 0x17, 0xdd, 0x1f, 0xfe, 0xe0, 0x0c, 0x3e, 0x48, 0xf5,
        0x17, 0x2e, 0xd3, 0x42, 0xa7, 0xe9, 0xf5, 0xa5, 0x64, 0x7b, 0xbc, 0xc7, 0x20, 0x28, 0xa1,
        0xac, 0xeb,
    ];
    let expected_iv = [
        0x15, 0x53, 0x2a, 0x39, 0x9f, 0xf8, 0x5c, 0x69, 0x53, 0x35, 0xf2, 0x02, 0x9f, 0x35, 0xe7,
        0xc0, 0xe8, 0x67, 0x4b, 0x28, 0xc6, 0x7f, 0xa6, 0x70, 0x2c, 0x41, 0x24, 0xae, 0xf2, 0x46,
        0x4d, 0xb1, 0xf8, 0xfe, 0x3f, 0x6a, 0x96, 0xef, 0x64, 0xd3, 0xb2, 0x1d, 0xaa, 0x09, 0xae,
        0xce, 0x3f, 0xeb, 0x36, 0x5d, 0x0e, 0x35, 0xab, 0x8b, 0xef, 0x34, 0x97, 0xfa, 0x70, 0xeb,
        0xe2, 0xc3, 0x98, 0xc2,
    ];
    let fixture = Fixture::signed(chain());
    let material = fixed_exchange(&fixture);
    let peer = license::derive(&fixture.root, &fixture.license, NOW).expect("synthetic peer");
    assert_eq!(peer.point.compress().to_bytes(), expected_peer);
    assert_eq!(material.ephemeral_public(), &expected_public);
    assert!(material.session_iv() == &expected_iv);
}

#[test]
fn replayed_signature_does_not_bind_beta() {
    let mut fixture = Fixture::signed(chain());
    let first = fixed_exchange(&fixture);
    fixture.beta[0] ^= 1;
    let replay = fixed_exchange(&fixture);
    assert_eq!(first.ephemeral_public(), replay.ephemeral_public());
    let (a, b) = (first.session_iv(), replay.session_iv());
    assert!(a[..10] == b[..10] && a[10] ^ b[10] == 1 && a[11..] == b[11..]);
}

#[test]
fn signature_and_pin_gate_the_exact_reply_before_license_processing() {
    let mut fixture = Fixture::signed(chain());
    let mut missing = fixture.inputs();
    missing.pin = None;
    reject(missing, Error::MissingPin);
    for pin in [&[][..], &omega(&signer(18)), &fixture.pin[1..]] {
        let mut wrong = fixture.inputs();
        wrong.pin = Some(pin);
        reject(wrong, Error::PinMismatch);
    }
    let mut legacy = fixture.inputs();
    legacy.reply = ServerReply::Legacy;
    reject(legacy, Error::Legacy);
    fixture.wire[0] ^= 1;
    reject(fixture.inputs(), Error::InvalidKey);
    fixture.wire = omega(&signer(18));
    reject(fixture.inputs(), Error::PinMismatch);
    fixture.wire = fixture.pin.clone();
    fixture.license[47] ^= 1; // Opaque issuer byte.
    reject(fixture.inputs(), Error::InvalidSignature);
    fixture.license[0] = 2;
    fixture.root = [0; 32];
    reject(fixture.inputs(), Error::InvalidSignature);

    let mut fixture = Fixture::signed(chain());
    fixture.proof[6] ^= 1;
    reject(fixture.inputs(), Error::InvalidSignature);
}

#[test]
fn fresh_entropy_even_on_replay_and_no_fallback() {
    let fixture = Fixture::signed(chain());
    let run = || derive_exchange(fixture.inputs(), || Some(NOW)).expect("OS entropy");
    let first = run();
    let second = run();
    assert_ne!(first.ephemeral_public(), second.ephemeral_public());
    assert!(first.session_iv() != second.session_iv());
    let failed = derive_with(fixture.inputs(), || Some(NOW), |_| None);
    assert_eq!(failed.err(), Some(Error::EntropyUnavailable));
}

#[test]
fn setup_and_windows_are_rechecked_before_output() {
    let fixture = Fixture::signed(chain());
    let stopped = derive_with(fixture.inputs(), || None, |_| panic!("stale setup"));
    assert_eq!(stopped.err(), Some(Error::SetupExpiredOrChanged));
    for (after, expected) in [
        (None, Error::SetupExpiredOrChanged),
        (Some(EPOCH + u64::from(END)), Error::InvalidWindow),
    ] {
        let mut checks = [Some(NOW), after].into_iter();
        let result = derive_exchange(fixture.inputs(), || checks.next().expect("two checks"));
        assert_eq!(result.err(), Some(expected));
        assert_eq!(checks.len(), 0);
    }
}

#[test]
fn all_windows_must_overlap_at_both_checks_without_u32_wrap() {
    let mut bytes = chain();
    // Narrow only the first block's validity.
    let start = (NOW - EPOCH) as u32;
    bytes[35..39].copy_from_slice(&start.to_be_bytes());
    bytes[39..43].copy_from_slice(&(start + 1).to_be_bytes());
    let fixture = Fixture::signed(bytes.clone());
    let run = |before, after| {
        let mut checks = [before, after].into_iter();
        derive_exchange(fixture.inputs(), || checks.next()).err()
    };
    assert_eq!(run(NOW, NOW), None);
    assert_eq!(run(NOW - 1, NOW), Some(Error::InvalidWindow));
    assert_eq!(run(NOW, NOW + 1), Some(Error::InvalidWindow));
    for end in [start, start - 1] {
        bytes[39..43].copy_from_slice(&end.to_be_bytes());
        reject(
            Fixture::signed(bytes.clone()).inputs(),
            Error::InvalidWindow,
        );
    }

    let mut bytes = vec![1];
    bytes.extend(block(11, 32, &[]));
    bytes[39..43].copy_from_slice(&u32::MAX.to_be_bytes());
    let fixture = Fixture::signed(bytes);
    let end = EPOCH + u64::from(u32::MAX);
    assert!(derive_exchange(fixture.inputs(), || Some(end - 1)).is_ok());
    let expired = derive_exchange(fixture.inputs(), || Some(end));
    assert_eq!(expired.err(), Some(Error::InvalidWindow));
}

#[test]
fn reject_truncated_unknown_and_unterminated_blocks() {
    let mut leaf = vec![1];
    leaf.extend(block(11, 32, &[]));
    for end in 1..leaf.len() {
        let truncated = Fixture::signed(leaf[..end].to_vec());
        reject(truncated.inputs(), Error::InvalidLicense);
    }
    for (offset, value) in [(0, 0), (0, 2), (1, 1), (34, 33)] {
        let mut bad = leaf.clone();
        bad[offset] = value;
        reject(Fixture::signed(bad).inputs(), Error::InvalidLicense);
    }
    for (kind, payload) in [
        (0, &[1, 2, 3, 0][..]),
        (0, b"1234no NUL"),
        (2, b"1234\0"),
        (2, b"12345no NUL"),
        (8, &[1]),
        (8, &[1, 1]),
        (8, &[1, 1, 255, 1]),
        (8, &[1, 2, 1, 42]),
        (32, &[0]),
    ] {
        let mut bad = vec![1];
        bad.extend(block(11, kind, payload));
        reject(Fixture::signed(bad).inputs(), Error::InvalidLicense);
    }
    let mut no_leaf = chain();
    no_leaf.truncate(no_leaf.len() - 42);
    reject(Fixture::signed(no_leaf).inputs(), Error::InvalidLicense);
    leaf.extend(block(11, 32, &[]));
    reject(Fixture::signed(leaf).inputs(), Error::InvalidLicense);
}

#[test]
fn block_and_byte_limits_are_inclusive() {
    let mut bytes = vec![1];
    for _ in 0..7 {
        bytes.extend(block(3, 0, b"1234A\0"));
    }
    bytes.extend(block(11, 32, &[]));
    let accepts = |bytes| {
        assert!(derive_exchange(Fixture::signed(bytes).inputs(), || Some(NOW)).is_ok());
    };
    accepts(bytes.clone());
    bytes.splice(1..1, block(3, 0, b"1234B\0"));
    reject(Fixture::signed(bytes).inputs(), Error::InvalidLicense);

    let mut bytes = vec![1];
    bytes.extend(block(3, 0, b"1234"));
    bytes.resize(MAX_LICENSE_BYTES - 43, b'A');
    bytes.push(0);
    bytes.extend(block(11, 32, &[]));
    accepts(bytes.clone());
    bytes.insert(47, b'B');
    reject(Fixture::signed(bytes).inputs(), Error::InvalidLicenseLength);
}

#[test]
fn reject_bad_root_and_block_encodings_and_subgroups() {
    let identity = EdwardsPoint::identity().compress().to_bytes();
    let mut negative_zero = identity;
    negative_zero[31] |= 0x80;
    let mut unreduced = [0xff; 32];
    unreduced[0] = 0xed;
    unreduced[31] = 0x7f;
    let mut off_curve = [0; 32];
    off_curve[0] = 2;
    for key in [
        identity,
        negative_zero,
        unreduced,
        off_curve,
        EIGHT_TORSION[1].compress().to_bytes(),
        (point(3) + EIGHT_TORSION[1]).compress().to_bytes(),
    ] {
        let mut fixture = Fixture::signed(chain());
        fixture.root = key;
        reject(fixture.inputs(), Error::InvalidPoint);
        let mut bytes = chain();
        bytes[2..34].copy_from_slice(&key);
        reject(Fixture::signed(bytes).inputs(), Error::InvalidPoint);
    }
}

#[test]
fn reject_intermediate_and_final_cancellation() {
    for first in [block(3, 0, b"1234A\0"), block(3, 32, &[])] {
        let mut bytes = vec![1];
        bytes.extend(&first);
        if first[33] != 32 {
            bytes.extend(block(11, 32, &[]));
        }
        let mut fixture = Fixture::signed(bytes);
        let digest = Sha512::digest(&first[1..]);
        let mut scalar = [0; 32];
        scalar.copy_from_slice(&digest[..32]);
        fixture.root = (-point(3).mul_clamped(scalar)).compress().to_bytes();
        reject(fixture.inputs(), Error::InvalidPoint);
    }
}

#[test]
fn wire_compatibility_never_substitutes_for_a_pinned_signature() {
    let mut f = Fixture::signed(chain());
    let inspect = |f: &Fixture, now| inspect_untrusted_encoding(&f.wire, &f.proof, &f.license, now);
    assert_eq!(inspect(&f, NOW), Ok(()));
    assert_eq!(
        inspect(&f, EPOCH + u64::from(END)),
        Err(Error::InvalidWindow)
    );
    // A different well-formed signature still passes syntax only.
    f.proof = Fixture::signed(vec![1]).proof;
    assert_eq!(inspect(&f, NOW), Ok(()));
    reject(f.inputs(), Error::InvalidSignature);
    f.license.pop();
    assert_eq!(inspect(&f, NOW), Err(Error::InvalidLicense));
    f.proof.push(0);
    assert_eq!(inspect(&f, NOW), Err(Error::InvalidSignature));
    f.wire.clear();
    assert_eq!(inspect(&f, NOW), Err(Error::InvalidKey));
}
