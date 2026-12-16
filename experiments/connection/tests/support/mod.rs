//! Synthetic data shared by the in-memory and coordinator-only paths.
use aes::Aes128;
use curve25519_dalek::{edwards::EdwardsPoint, scalar::Scalar};
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use std::ops::Range;
use ts6_session::transport::init1::{ClientBuild, MobileOs};

pub const KEY: [u8; 16] = [0x59; 16];
pub const NONCE: [u8; 16] = [0xb7; 16];
pub const FIRST_ID: u16 = u16::MAX;
pub const RANDOM: [u8; 4] = [7, 8, 9, 10];
pub const DEADLINE: u64 = 5_000;
pub const LICENSE_EPOCH: u64 = 0x50e2_2700;
pub const NOW: u64 = LICENSE_EPOCH + 50;
pub const PIN_SEED: u8 = 41;

pub fn build() -> ClientBuild<'static> {
    ClientBuild::loopback_fixture(MobileOs::Android, "Synthetic probe", &[42; 64], 81)
        .expect("test descriptor")
}

pub fn cookie(nonce: [u8; 4]) -> Vec<u8> {
    let mut packet = b"TS3INIT1\0\x65\x08\x01".to_vec();
    packet.extend([29; 16]);
    packet.extend(nonce.into_iter().rev());
    packet
}

pub fn challenge() -> Vec<u8> {
    let mut packet = b"TS3INIT1\0\x65\x08\x03".to_vec();
    for number in [4, 11] {
        packet.extend([0; 63]);
        packet.push(number);
    }
    packet.extend(3u32.to_be_bytes());
    packet.extend([23; 100]);
    packet
}

pub fn point(n: u64) -> [u8; 32] {
    EdwardsPoint::mul_base(&Scalar::from(n))
        .compress()
        .to_bytes()
}

fn signer(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32].into()).expect("fixture scalar")
}

pub fn omega(seed: u8) -> Vec<u8> {
    let public = signer(seed).verifying_key().to_encoded_point(false);
    let mut der = vec![0x30, 0, 3, 2, 7, 0, 2, 1, 32];
    for coordinate in public.as_bytes()[1..].as_chunks::<32>().0 {
        let first = coordinate.iter().position(|&b| b != 0).unwrap_or(31);
        let magnitude = &coordinate[first..];
        let pad = u8::from(magnitude[0] >= 128);
        der.extend([2, magnitude.len() as u8 + pad]);
        if pad != 0 {
            der.push(0);
        }
        der.extend(magnitude);
    }
    der[1] = (der.len() - 2) as u8;
    der
}

fn field(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let mut word = [0; 4];
        word[1..=chunk.len()].copy_from_slice(chunk);
        for shift in [18, 12, 6, 0].into_iter().take(chunk.len() + 1) {
            let index = (u32::from_be_bytes(word) >> shift) & 63;
            text.push(char::from(DIGITS[index as usize]));
        }
        text.extend(std::iter::repeat_n('=', 3 - chunk.len()));
    }
    text.replace('/', "\\/")
}

fn fragment(id: u16, body: &str, key: &[u8; 16], nonce: &[u8; 16]) -> Vec<u8> {
    let [hi, lo] = id.to_be_bytes();
    let header = [hi, lo, 0x32];
    let mut bytes = body.as_bytes().to_vec();
    let tag = Eax::<Aes128, U8>::new(key.into())
        .encrypt_in_place_detached(nonce.into(), &header, &mut bytes)
        .expect("fixture framing");
    [tag.as_slice(), &header, &bytes].concat()
}

pub fn frames() -> [Vec<u8>; 2] {
    frames_with(FIRST_ID, &KEY, &NONCE)
}

pub fn frames_with(first: u16, key: &[u8; 16], nonce: &[u8; 16]) -> [Vec<u8>; 2] {
    frames_with_window(first, key, nonce, 10..100)
}

pub fn frames_with_window(
    first: u16,
    key: &[u8; 16],
    nonce: &[u8; 16],
    window: Range<u32>,
) -> [Vec<u8>; 2] {
    let mut chain = vec![1];
    for (scalar, kind, payload) in [(13, 0, &b"abcdLab\0"[..]), (17, 32, &[])] {
        chain.push(0);
        chain.extend(point(scalar));
        chain.push(kind);
        chain.extend(window.start.to_be_bytes());
        chain.extend(window.end.to_be_bytes());
        chain.extend(payload);
    }
    let signature: Signature = signer(PIN_SEED).sign(&chain);
    let start = format!(
        "initivexpand2 l={} omega={} ",
        field(&chain),
        field(&omega(PIN_SEED))
    );
    let end = format!(
        "proof={} beta={}",
        field(signature.to_der().as_bytes()),
        field(&[0xa7; 54])
    );
    [
        fragment(first, &start, key, nonce),
        fragment(first.wrapping_add(1), &end, key, nonce),
    ]
}

pub fn valid_ack(packet: &[u8], id: u16, command: u16) -> bool {
    valid_ack_with(packet, id, command, 0x231, &KEY, &NONCE)
}

pub fn valid_ack_with(
    packet: &[u8],
    id: u16,
    command: u16,
    client: u16,
    key: &[u8; 16],
    nonce: &[u8; 16],
) -> bool {
    if packet.len() != 15 {
        return false;
    }
    let (tag, rest) = packet.split_at(8);
    let (header, payload) = rest.split_at(5);
    let [hi, lo] = id.to_be_bytes();
    let mut decoded = payload.to_vec();
    let [client_hi, client_lo] = client.to_be_bytes();
    header == [hi, lo, client_hi, client_lo, 6]
        && Eax::<Aes128, U8>::new(key.into())
            .decrypt_in_place_detached(nonce.into(), header, &mut decoded, tag.into())
            .is_ok()
        && decoded == command.to_be_bytes()
}
