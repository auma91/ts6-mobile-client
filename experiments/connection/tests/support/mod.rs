//! Synthetic data shared by the in-memory and coordinator-only paths.
use aes::Aes128;
use curve25519_dalek::{edwards::EdwardsPoint, scalar::Scalar};
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use std::{cell::Cell, net::SocketAddr, task::Poll};
use ts6_session::{
    ports::Clock,
    transport::{
        init1::{ClientBuild, MobileOs},
        resolver::{Answer, DnsError, PlatformDns, Query, Resolver},
        Attempt,
    },
};

pub const KEY: [u8; 16] = [0x59; 16];
pub const NONCE: [u8; 16] = [0xb7; 16];
pub const FIRST_ID: u16 = u16::MAX;
pub const RANDOM: [u8; 4] = [7, 8, 9, 10];
pub const DEADLINE: u64 = 5_000;
pub const NOW: u64 = 0x50e2_2700 + 50;
pub const PIN_SEED: u8 = 41;

#[derive(Clone, Copy)]
pub struct Time<'a>(pub &'a Cell<u64>);

impl Clock for Time<'_> {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

pub struct NoDns;

impl PlatformDns for NoDns {
    type Handle = ();
    fn start(&mut self, _: &Query) -> Result<(), DnsError> {
        panic!("loopback literal only")
    }
    fn poll(&mut self, _: &mut ()) -> Poll<(Query, Answer)> {
        unreachable!()
    }
    fn draw(&mut self, _: u32) -> u32 {
        unreachable!()
    }
}

pub fn preview(attempt: Attempt, addr: SocketAddr, clock: Time<'_>) -> Resolver<NoDns, Time<'_>> {
    assert!(addr.is_ipv4() && addr.ip().is_loopback());
    let mut resolver = Resolver::new(attempt.server, &addr.to_string(), NoDns, clock, DEADLINE)
        .expect("literal route");
    let mut op = resolver.resolve(attempt, DEADLINE).expect("resolve");
    assert_eq!(
        resolver.poll_resolution(&mut op),
        Poll::Ready(Ok((attempt, addr)))
    );
    resolver
}

pub fn build() -> ClientBuild<'static> {
    ClientBuild::new(MobileOs::Android, "Synthetic probe", &[42; 64], 81).expect("test descriptor")
}

pub fn cookie() -> Vec<u8> {
    let mut packet = b"TS3INIT1\0\x65\x08\x01".to_vec();
    packet.extend([29; 16]);
    packet.extend(RANDOM.into_iter().rev());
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

fn fragment(id: u16, body: &str) -> Vec<u8> {
    let [hi, lo] = id.to_be_bytes();
    let header = [hi, lo, 0x32];
    let mut bytes = body.as_bytes().to_vec();
    let tag = Eax::<Aes128, U8>::new((&KEY).into())
        .encrypt_in_place_detached((&NONCE).into(), &header, &mut bytes)
        .expect("fixture framing");
    [tag.as_slice(), &header, &bytes].concat()
}

pub fn frames() -> [Vec<u8>; 2] {
    let mut chain = vec![1];
    for (scalar, kind, payload) in [(13, 0, &b"abcdLab\0"[..]), (17, 32, &[])] {
        chain.push(0);
        chain.extend(point(scalar));
        chain.push(kind);
        chain.extend(10u32.to_be_bytes());
        chain.extend(100u32.to_be_bytes());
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
        fragment(FIRST_ID, &start),
        fragment(FIRST_ID.wrapping_add(1), &end),
    ]
}
