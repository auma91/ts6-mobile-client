//! Server-side receipt for the synthetic `frames_with` license chain.

use aes::Aes128;
use curve25519_dalek::{
    edwards::CompressedEdwardsY,
    scalar::{clamp_integer, Scalar},
    traits::IsIdentity,
};
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use p256::{
    ecdsa::{signature::Verifier, Signature, VerifyingKey},
    EncodedPoint, FieldBytes,
};
use sha2::{Digest, Sha256, Sha512};

type Cipher = Eax<Aes128, U8>;
const BETA: [u8; 54] = [0xa7; 54];

/// Verify the disposable proof and return the first server ACK for Command 1.
/// Accepts complete fixture datagrams and panics on malformed or mismatched input.
pub(crate) fn receipt(step4: &[u8], clientek: &[u8], key: &[u8; 16], nonce: &[u8; 16]) -> [u8; 13] {
    let (alpha, verifier) = step4_fields(step4);
    let client_header = [0, 1, 0, 0, 0x22];
    let (tag, packet) = clientek.split_first_chunk::<8>().expect("clientek tag");
    let mut command = packet
        .strip_prefix(&client_header)
        .expect("clientek header")
        .to_vec();
    Cipher::new(key.into())
        .decrypt_in_place_detached(nonce.into(), &client_header, &mut command, tag.into())
        .expect("clientek authentication");
    let (ek, proof) = std::str::from_utf8(&command)
        .ok()
        .and_then(|text| text.strip_prefix("clientek ek="))
        .and_then(|fields| fields.split_once(" proof="))
        .expect("clientek fields");
    let ek: [u8; 32] = base64(ek)
        .try_into()
        .unwrap_or_else(|_| panic!("clientek public length"));
    let signature = Signature::from_der(&base64(proof)).expect("clientek signature encoding");
    let mut message = [0; 86];
    message[..32].copy_from_slice(&ek);
    message[32..].copy_from_slice(&BETA);
    verifier
        .verify(&message, &signature)
        .expect("clientek proof");

    let encoded = CompressedEdwardsY(ek);
    let point = encoded.decompress().expect("clientek public point");
    assert!(
        point.compress() == encoded && !point.is_identity() && point.is_torsion_free(),
        "clientek public subgroup"
    );
    let shared = point * license_scalar();
    let mut iv = Sha512::digest(shared.compress().as_bytes());
    for (byte, mask) in iv.iter_mut().zip(alpha.into_iter().chain(BETA)) {
        *byte ^= mask;
    }

    // Server direction, ACK type, generation zero. ACK ID zero leaves the key unchanged.
    let material = Sha256::new()
        .chain_update([0x30, 6, 0, 0, 0, 0])
        .chain_update(iv)
        .finalize();
    let ack_header = [0, 0, 6];
    let mut body = 1u16.to_be_bytes();
    let tag = Cipher::new_from_slice(&material[..16])
        .expect("fixture ACK key length")
        .encrypt_in_place_detached((&material[16..]).into(), &ack_header, &mut body)
        .expect("fixture ACK encryption");
    let mut ack = [0; 13];
    ack[..8].copy_from_slice(&tag);
    ack[8..11].copy_from_slice(&ack_header);
    ack[11..].copy_from_slice(&body);
    ack
}

fn license_scalar() -> Scalar {
    // The fixture publishes basepoint multiples. Hash each block from its
    // public point through the end of its payload, excluding the key-type byte.
    let mut license = Scalar::from(7u64);
    for (scalar, kind, payload) in [(13u64, 0, &b"abcdLab\0"[..]), (17, 32, &[])] {
        let digest = Sha512::new()
            .chain_update(super::support::point(scalar))
            .chain_update([kind])
            .chain_update(10u32.to_be_bytes())
            .chain_update(100u32.to_be_bytes())
            .chain_update(payload)
            .finalize();
        let mut weight = [0; 32];
        weight.copy_from_slice(&digest[..32]);
        license += Scalar::from(scalar) * Scalar::from_bytes_mod_order(clamp_integer(weight));
    }
    license
}

fn step4_fields(packet: &[u8]) -> ([u8; 10], VerifyingKey) {
    assert!(
        packet.starts_with(b"TS3INIT1\0\x65\0\0\x08") && packet.get(17) == Some(&4),
        "Init1 step-4 header"
    );
    let (alpha, omega) = packet
        .get(314..)
        .and_then(|body| std::str::from_utf8(body).ok())
        .and_then(|text| text.strip_prefix("clientinitiv alpha="))
        .and_then(|fields| fields.strip_suffix(" ot=1 ip="))
        .and_then(|fields| fields.split_once(" omega="))
        .expect("Init1 step-4 fields");
    let alpha = base64(alpha)
        .try_into()
        .unwrap_or_else(|_| panic!("Init1 alpha length"));
    let verifier = omega_key(&base64(omega)).expect("Init1 omega point");
    (alpha, verifier)
}

fn omega_key(der: &[u8]) -> Option<VerifyingKey> {
    let [0x30, length @ 0..=77, 3, 2, 7, 0, 2, 1, 32, coordinates @ ..] = der else {
        return None;
    };
    if usize::from(*length) != der.len() - 2 {
        return None;
    }
    let (x, rest) = coordinate(coordinates)?;
    let (y, rest) = coordinate(rest)?;
    if !rest.is_empty() {
        return None;
    }
    VerifyingKey::from_encoded_point(&EncodedPoint::from_affine_coordinates(&x, &y, false)).ok()
}

fn coordinate(der: &[u8]) -> Option<(FieldBytes, &[u8])> {
    let [2, length @ 1..=33, tail @ ..] = der else {
        return None;
    };
    let (integer, rest) = tail.split_at_checked(usize::from(*length))?;
    let magnitude = match integer {
        [0, 0x80..=0xff, ..] => &integer[1..],
        [0, _, ..] => return None,
        [0..=0x7f, ..] => integer,
        _ => return None,
    };
    let mut bytes = FieldBytes::default();
    let start = bytes.len().checked_sub(magnitude.len())?;
    bytes[start..].copy_from_slice(magnitude);
    Some((bytes, rest))
}

fn base64(field: &str) -> Vec<u8> {
    let text = field.replace("\\/", "/");
    let (groups, tail) = text.as_bytes().as_chunks::<4>();
    assert!(
        !groups.is_empty() && tail.is_empty(),
        "fixture Base64 length"
    );
    let mut output = Vec::with_capacity(groups.len() * 3);
    for (index, &[a, b, c, d]) in groups.iter().enumerate() {
        let (a, b) = (sextet(a), sextet(b));
        output.push(a << 2 | b >> 4);
        let last = index + 1 == groups.len();
        if last && c == b'=' && d == b'=' && b & 15 == 0 {
            break;
        }
        let c = sextet(c);
        output.push(b << 4 | c >> 2);
        if last && d == b'=' && c & 3 == 0 {
            break;
        }
        output.push(c << 6 | sextet(d));
    }
    output
}

fn sextet(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => panic!("fixture Base64 digit"),
    }
}
