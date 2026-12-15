use super::{chain, chain_blocks, signer, Fixture, END, EPOCH, NOW};
use crate::{derive_candidate, ActiveSetup, Error};
use curve25519_dalek::{
    edwards::CompressedEdwardsY,
    scalar::{clamp_integer, Scalar},
};
use sha2::{Digest, Sha512};
use std::{cell::Cell, net::SocketAddr, num::NonZeroU64, task::Poll};
use ts6_session::{
    ports::Clock,
    transport::{
        init1::{
            ClientBuild, DisposableProvider, DisposablePublic, MobileOs, Response, SolvedChallenge,
        },
        resolver::{Answer, DnsError, PlatformDns, Query, Resolver},
        Attempt, Failure,
    },
};

const DEADLINE: u64 = 1500;

#[path = "clientek_tests.rs"]
mod clientek;

fn attempt() -> Attempt {
    Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    }
}

fn newer_attempt() -> Attempt {
    Attempt {
        epoch: NonZeroU64::MIN.saturating_add(1),
        ..attempt()
    }
}

fn endpoint() -> SocketAddr {
    ([127, 0, 0, 1], 9999).into()
}

fn other_endpoint() -> SocketAddr {
    ([127, 0, 0, 1], 9998).into()
}

fn live() -> ActiveSetup {
    ActiveSetup {
        attempt: attempt(),
        endpoint: endpoint(),
        unix_seconds: NOW,
    }
}

#[derive(Clone)]
struct Time<'a>(&'a Cell<u64>);

impl Clock for Time<'_> {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

struct NoDns;

impl PlatformDns for NoDns {
    type Handle = ();

    fn start(&mut self, _: &Query) -> Result<Self::Handle, DnsError> {
        panic!("literal fixture must not use DNS")
    }

    fn poll(&mut self, _: &mut Self::Handle) -> Poll<(Query, Answer)> {
        panic!("literal fixture must not use DNS")
    }

    fn draw(&mut self, _: u32) -> u32 {
        panic!("literal fixture must not use DNS")
    }
}

struct Disposable([u8; 10]);

impl DisposableProvider for Disposable {
    fn fresh(&mut self) -> Option<DisposablePublic> {
        let point = signer(19).verifying_key().to_encoded_point(false);
        Some(DisposablePublic::new(
            (*point.x()?).into(),
            (*point.y()?).into(),
            self.0,
        ))
    }
}

fn solved(time: &Cell<u64>) -> SolvedChallenge<Time<'_>> {
    let attempt = attempt();
    let endpoint = endpoint();
    let mut resolver = Resolver::new(
        attempt.server,
        &endpoint.to_string(),
        NoDns,
        Time(time),
        DEADLINE,
    )
    .expect("fixture route");
    let mut lookup = resolver.resolve(attempt, DEADLINE).expect("literal lookup");
    assert_eq!(
        resolver.poll_resolution(&mut lookup),
        Poll::Ready(Ok((attempt, endpoint)))
    );
    let build = ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[7; 64], 123)
        .expect("synthetic build metadata");
    let mut opening = resolver
        .begin_init1(attempt.epoch, endpoint, &build, 123, [1, 2, 3, 4])
        .expect("approved opening");
    assert!(opening.outbound().expect("hello").is_some());
    let mut cookie = b"TS3INIT1\x00\x65\x08\x01".to_vec();
    cookie.extend(0..16);
    cookie.extend([4, 3, 2, 1]);
    assert!(opening
        .receive(attempt, endpoint, &cookie)
        .expect("cookie")
        .is_none());
    assert!(opening.outbound().expect("echo").is_some());

    let mut packet = b"TS3INIT1\x00\x65\x08\x03".to_vec();
    packet.extend([0; 63]);
    packet.push(3);
    packet.extend([0; 62]);
    packet.extend([1, 1]); // Modulus 257.
    packet.extend(3u32.to_be_bytes());
    packet.extend(100..200);
    let challenge = opening
        .receive(attempt, endpoint, &packet)
        .expect("challenge datagram")
        .expect("accepted challenge");
    let mut puzzle = opening.into_puzzle(challenge).expect("fixture puzzle");
    let Poll::Ready(Ok(solved)) = puzzle.poll(3) else {
        panic!("small fixture puzzle must finish");
    };
    solved
}

fn response(time: &Cell<u64>, alpha: [u8; 10], issue: bool) -> Response<Time<'_>> {
    let attempt = attempt();
    let endpoint = endpoint();
    let mut response = solved(time)
        .into_response(attempt, endpoint, &mut Disposable(alpha))
        .expect("fixture response");
    if issue {
        let (destination, bytes) = response.first(attempt, endpoint).expect("issued response");
        assert_eq!(destination, endpoint);
        let field = format!("clientinitiv alpha={} omega=", escaped_base64(&alpha));
        assert!(bytes
            .windows(field.len())
            .any(|bytes| bytes == field.as_bytes()));
    }
    response
}

fn escaped_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::new();
    for chunk in bytes.chunks(3) {
        let mut block = [0; 3];
        block[..chunk.len()].copy_from_slice(chunk);
        let [a, b, c] = block;
        let sextets = [
            a >> 2,
            (a & 3) << 4 | b >> 4,
            (b & 15) << 2 | c >> 6,
            c & 63,
        ];
        for index in sextets.into_iter().take(chunk.len() + 1) {
            let digit = char::from(ALPHABET[usize::from(index)]);
            if digit == '/' {
                encoded.push('\\');
            }
            encoded.push(digit);
        }
        encoded.extend(std::iter::repeat_n('=', 3 - chunk.len()));
    }
    encoded
}

fn command(fixture: &Fixture) -> String {
    format!(
        "initivexpand2 l={} omega={} proof={} beta={} alpha=AAAA",
        escaped_base64(&fixture.license),
        escaped_base64(&fixture.wire),
        escaped_base64(&fixture.proof),
        escaped_base64(&fixture.beta)
    )
}

#[test]
fn issued_response_and_signed_wire_input_match_synthetic_server_agreement() {
    let fixture = Fixture::signed(chain());
    let time = Cell::new(0);
    let response = response(&time, fixture.alpha, true);
    time.set(DEADLINE - 1);
    let candidate = derive_candidate(
        response,
        attempt(),
        endpoint(),
        command(&fixture).as_bytes(),
        Some(&fixture.pin),
        &fixture.root,
        || Some(live()),
    )
    .expect("scoped candidate");
    let material = candidate
        .into_material(attempt(), endpoint())
        .expect("same setup handoff");

    // Calculate from the synthetic server's private scalar and the returned
    // client public point. The server's alpha extension is deliberately false.
    let mut server = Scalar::from(2u64);
    for (key, block) in chain_blocks() {
        let hash = Sha512::digest(&block[1..]);
        let first = hash[..32].try_into().expect("first 32 hash bytes");
        server += Scalar::from(key) * Scalar::from_bytes_mod_order(clamp_integer(first));
    }
    let client = CompressedEdwardsY(*material.ephemeral_public())
        .decompress()
        .expect("client public point");
    let mut expected = Sha512::digest((client * server).compress().as_bytes());
    for (byte, mask) in expected
        .iter_mut()
        .zip(fixture.alpha.iter().chain(&fixture.beta))
    {
        *byte ^= mask;
    }
    assert!(material.session_iv().as_slice() == expected.as_slice());
}

#[test]
fn reject_unissued_expired_stale_or_wrong_source_commands() {
    let fixture = Fixture::signed(chain());
    let command = command(&fixture);
    for (issue, now, callback_attempt, source, failure) in [
        (false, 0, attempt(), endpoint(), Failure::InvalidState),
        (true, DEADLINE, attempt(), endpoint(), Failure::Timeout),
        (true, 0, newer_attempt(), endpoint(), Failure::Stale),
        (true, 0, attempt(), other_endpoint(), Failure::Endpoint),
        (
            true,
            0,
            attempt(),
            ([192, 0, 2, 78], 9999).into(),
            Failure::Endpoint,
        ),
    ] {
        let time = Cell::new(0);
        let response = response(&time, fixture.alpha, issue);
        time.set(now);
        // Even if the owner's current sample matches the input labels, the
        // issued response's own attempt and source must match as well.
        let result = derive_candidate(
            response,
            callback_attempt,
            source,
            command.as_bytes(),
            Some(&fixture.pin),
            &fixture.root,
            || {
                Some(ActiveSetup {
                    attempt: callback_attempt,
                    endpoint: source,
                    ..live()
                })
            },
        );
        assert_eq!(result.err(), Some(Error::Init1(failure)));
    }
    let time = Cell::new(0);
    let result = derive_candidate(
        response(&time, fixture.alpha, true),
        attempt(),
        endpoint(),
        command.as_bytes(),
        Some(&fixture.pin),
        &fixture.root,
        || {
            Some(ActiveSetup {
                attempt: newer_attempt(),
                ..live()
            })
        },
    );
    assert_eq!(result.err(), Some(Error::Init1(Failure::Stale)));
}

#[test]
fn require_external_pin_and_current_unix_time() {
    let fixture = Fixture::signed(chain());
    let other = super::omega(&signer(18));
    let command = command(&fixture);
    let time = Cell::new(0);
    for (pin, unix_seconds, expected) in [
        (None, NOW, Error::MissingPin),
        (Some(other.as_slice()), NOW, Error::PinMismatch),
        (
            Some(fixture.pin.as_slice()),
            EPOCH + u64::from(END),
            Error::InvalidWindow,
        ),
    ] {
        let result = derive_candidate(
            response(&time, fixture.alpha, true),
            attempt(),
            endpoint(),
            command.as_bytes(),
            pin,
            &fixture.root,
            || {
                Some(ActiveSetup {
                    unix_seconds,
                    ..live()
                })
            },
        );
        assert_eq!(result.err(), Some(expected));
    }
}

#[test]
fn discard_result_when_scope_or_time_changes_during_agreement() {
    let fixture = Fixture::signed(chain());
    let command = command(&fixture);
    for (now, mut after, expected) in [
        (DEADLINE, Some(live()), Error::SetupExpiredOrChanged),
        (
            0,
            Some(ActiveSetup {
                attempt: newer_attempt(),
                ..live()
            }),
            Error::SetupExpiredOrChanged,
        ),
        (0, None, Error::SetupExpiredOrChanged),
        (
            0,
            Some(ActiveSetup {
                unix_seconds: EPOCH + u64::from(END),
                ..live()
            }),
            Error::InvalidWindow,
        ),
    ] {
        let time = Cell::new(0);
        let mut samples = 0;
        let result = derive_candidate(
            response(&time, fixture.alpha, true),
            attempt(),
            endpoint(),
            command.as_bytes(),
            Some(&fixture.pin),
            &fixture.root,
            || {
                samples += 1;
                if samples < 3 {
                    return Some(live());
                }
                time.set(now);
                after.take()
            },
        );
        assert_eq!(result.err(), Some(expected));
        assert_eq!(samples, 3);
    }
}

#[test]
fn recheck_original_scope_and_both_clocks_at_handoff() {
    let fixture = Fixture::signed(chain());
    let command = command(&fixture);
    for (requested, destination, still_active, now, expected) in [
        (
            newer_attempt(),
            endpoint(),
            Some(live()),
            0,
            Error::Init1(Failure::Stale),
        ),
        (
            attempt(),
            other_endpoint(),
            Some(live()),
            0,
            Error::Init1(Failure::Endpoint),
        ),
        (attempt(), endpoint(), None, 0, Error::SetupExpiredOrChanged),
        (
            attempt(),
            endpoint(),
            Some(ActiveSetup {
                endpoint: other_endpoint(),
                ..live()
            }),
            0,
            Error::Init1(Failure::Endpoint),
        ),
        (
            attempt(),
            endpoint(),
            Some(live()),
            DEADLINE,
            Error::Init1(Failure::Timeout),
        ),
        (
            attempt(),
            endpoint(),
            Some(ActiveSetup {
                unix_seconds: EPOCH + u64::from(END),
                ..live()
            }),
            0,
            Error::InvalidWindow,
        ),
    ] {
        let time = Cell::new(0);
        let mut samples = 0;
        let mut still_active = still_active;
        let candidate = derive_candidate(
            response(&time, fixture.alpha, true),
            attempt(),
            endpoint(),
            command.as_bytes(),
            Some(&fixture.pin),
            &fixture.root,
            || {
                samples += 1;
                if samples <= 3 {
                    Some(live())
                } else {
                    still_active.take()
                }
            },
        )
        .expect("initially active setup");
        time.set(now);
        assert_eq!(
            candidate.into_material(requested, destination).err(),
            Some(expected)
        );
    }
}
