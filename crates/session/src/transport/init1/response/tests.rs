use super::*;
use crate::transport::init1::{ClientBuild, MobileOs, Opening};
use std::cell::Cell;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::task::Poll;

mod handoff;

// Deliberately not Clone. Each stage must move the opening's clock.
struct Time(Rc<Cell<u64>>);

impl Clock for Time {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

fn attempt() -> Attempt {
    Attempt {
        server: NonZeroU64::new(23).unwrap(),
        epoch: NonZeroU64::new(9).unwrap(),
    }
}

fn endpoint() -> SocketAddr {
    ([127, 0, 0, 1], 9999).into()
}

fn challenge() -> Vec<u8> {
    let mut packet = b"TS3INIT1\x00\x65\x08\x03".to_vec();
    packet.extend([0; 63]);
    packet.push(3);
    packet.extend([0; 62]);
    packet.extend([1, 1]); // n = 257
    packet.extend([0, 0, 0, 3]);
    packet.extend(100..200);
    packet
}

fn solve(now: &Rc<Cell<u64>>) -> SolvedChallenge<Time> {
    solve_with_clock(Time(now.clone()))
}

fn solve_with_clock<C: Clock>(clock: C) -> SolvedChallenge<C> {
    solve_packet(clock, &challenge())
}

fn solve_packet<C: Clock>(clock: C, packet: &[u8]) -> SolvedChallenge<C> {
    let build =
        ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[7; 64], 0x89ab_cdef).unwrap();
    let mut opening =
        Opening::new(clock, attempt(), endpoint(), 1500, &build, 1, [1, 2, 3, 4]).unwrap();
    opening.outbound().unwrap().unwrap();
    let mut cookie = b"TS3INIT1\x00\x65\x08\x01".to_vec();
    cookie.extend(0..16);
    cookie.extend([4, 3, 2, 1]);
    opening.receive(attempt(), endpoint(), &cookie).unwrap();
    opening.outbound().unwrap().unwrap();
    let accepted = opening
        .receive(attempt(), endpoint(), packet)
        .unwrap()
        .unwrap();
    let mut puzzle = opening.into_puzzle(accepted).unwrap();
    assert!(puzzle.poll(2).is_pending());
    let Poll::Ready(Ok(solved)) = puzzle.poll(1) else {
        panic!("expected a solved challenge")
    };
    assert!(matches!(
        puzzle.poll(1),
        Poll::Ready(Err(Failure::InvalidState))
    ));
    solved
}

#[derive(Default)]
struct Fixture {
    calls: usize,
    expire: Option<Rc<Cell<u64>>>,
    fail: bool,
}

impl DisposableProvider for Fixture {
    fn fresh(&mut self) -> Option<DisposablePublic> {
        self.calls += 1;
        if let Some(now) = &self.expire {
            now.set(1500);
        }
        if self.fail {
            return None;
        }
        // Invented coordinates test serialization only.
        let x = std::array::from_fn(|i| 0xe0 + i as u8);
        let mut y = [0; 32];
        y[2..].copy_from_slice(b"abcdefghijklmnopqrstuvwxyz{|}~");
        Some(DisposablePublic::new(
            x,
            y,
            [0xff, 0xee, 1, 0, 2, 0xff, 0xfe, 0x98, 0xfc, 0x55],
        ))
    }
}

#[test]
fn opening_through_step_four_matches_independent_wire_vector() {
    let now = Rc::new(Cell::new(10));
    let mut provider = Fixture::default();
    let mut response = solve(&now)
        .into_response(attempt(), endpoint(), &mut provider)
        .unwrap();
    let (destination, bytes) = response.first(attempt(), endpoint()).unwrap();
    assert_eq!(destination, endpoint());
    let mut expected = b"TS3INIT1\x00\x65\x00\x00\x08\x89\xab\xcd\xef\x04".to_vec();
    expected.extend(&challenge()[12..]);
    expected.extend([0; 63]);
    expected.push(136); // 3^8 mod 257

    // Independently assembled DER and standard Base64, then escaped '/'.
    expected.extend(br"clientinitiv alpha=\/+4BAAL\/\/pj8VQ== omega=");
    expected.extend(br"MEoDAgcAAgEgAiEA4OHi4+Tl5ufo6err7O3u7\/Dx8vP09fb3+Pn6+\/z9\/v8C");
    expected.extend(b"HmFiY2RlZmdoaWprbG1ub3BxcnN0dXZ3eHl6e3x9fg== ot=1 ip=");
    assert_eq!(bytes, expected);
    assert_eq!(provider.calls, 1);
}

fn other_scopes() -> [(Attempt, SocketAddr, Failure); 4] {
    [
        (
            Attempt {
                server: NonZeroU64::MIN,
                ..attempt()
            },
            endpoint(),
            Failure::Stale,
        ),
        (
            Attempt {
                epoch: NonZeroU64::MIN,
                ..attempt()
            },
            endpoint(),
            Failure::Stale,
        ),
        (attempt(), ([192, 0, 2, 78], 9999).into(), Failure::Endpoint),
        (attempt(), ([127, 0, 0, 1], 9987).into(), Failure::Endpoint),
    ]
}

#[test]
fn check_scope_and_time_before_requesting_material_and_fail_closed() {
    let now = Rc::new(Cell::new(0));
    let mut provider = Fixture::default();
    for (owner, destination, failure) in other_scopes() {
        assert!(matches!(
            solve(&now).into_response(owner, destination, &mut provider),
            Err(err) if err == failure
        ));
    }
    let solved = solve(&now);
    now.set(1500);
    assert!(matches!(
        solved.into_response(attempt(), endpoint(), &mut provider),
        Err(Failure::Timeout)
    ));
    assert_eq!(provider.calls, 0);

    now.set(1499);
    provider.fail = true;
    assert!(matches!(
        solve(&now).into_response(attempt(), endpoint(), &mut provider),
        Err(Failure::InvalidState)
    ));
    provider.expire = Some(now.clone());
    for fail in [false, true] {
        now.set(1499);
        provider.fail = fail;
        assert!(matches!(
            solve(&now).into_response(attempt(), endpoint(), &mut provider),
            Err(Failure::Timeout)
        ));
    }
    assert_eq!(provider.calls, 3);
}

#[test]
fn only_the_exact_repeat_can_replay_the_one_cached_packet() {
    let now = Rc::new(Cell::new(0));
    let mut provider = Fixture::default();
    let mut response = solve(&now)
        .into_response(attempt(), endpoint(), &mut provider)
        .unwrap();
    let original = challenge();
    assert!(response
        .replay(attempt(), endpoint(), &original)
        .unwrap()
        .is_none());
    for (owner, destination, failure) in other_scopes() {
        assert_eq!(response.first(owner, destination), Err(failure));
    }
    let first = response.first(attempt(), endpoint()).unwrap().1.to_vec();
    now.set(1001);
    assert_eq!(
        response.first(attempt(), endpoint()),
        Err(Failure::InvalidState)
    );
    for (owner, source, _) in other_scopes() {
        assert!(response.replay(owner, source, &original).unwrap().is_none());
    }
    for i in 0..original.len() {
        let mut changed = original.clone();
        changed[i] ^= 1;
        for packet in [&changed[..], &original[..i]] {
            assert!(response
                .replay(attempt(), endpoint(), packet)
                .unwrap()
                .is_none());
        }
    }
    let mut oversized = original.clone();
    oversized.push(0);
    assert!(response
        .replay(attempt(), endpoint(), &oversized)
        .unwrap()
        .is_none());
    for t in [1002, 1499] {
        now.set(t);
        assert_eq!(
            response.replay(attempt(), endpoint(), &original).unwrap(),
            Some((endpoint(), first.as_slice()))
        );
    }
    assert_eq!(provider.calls, 1);
    now.set(1500);
    assert_eq!(
        response.replay(attempt(), endpoint(), &original),
        Err(Failure::Timeout)
    );
    assert_eq!(
        response.replay(attempt(), endpoint(), &original),
        Err(Failure::InvalidState)
    );
}

#[test]
fn replay_requires_the_original_step_three_flag() {
    for flag in [0x08, 0x88] {
        let mut original = challenge();
        original[10] = flag;
        let mut flipped = original.clone();
        flipped[10] ^= 0x80;

        let now = Time(Rc::new(Cell::new(0)));
        let mut provider = Fixture::default();
        let mut response = solve_packet(now, &original)
            .into_response(attempt(), endpoint(), &mut provider)
            .unwrap();
        let first = response.first(attempt(), endpoint()).unwrap().1.to_vec();
        assert_eq!(&first[..13], b"TS3INIT1\x00\x65\x00\x00\x08");
        assert_eq!(
            response.replay(attempt(), endpoint(), &original).unwrap(),
            Some((endpoint(), first.as_slice())),
            "original step 3 flag {flag:#04x}"
        );
        assert_eq!(
            response.replay(attempt(), endpoint(), &flipped).unwrap(),
            None,
            "flipped step 3 flag {flag:#04x}"
        );
        assert_eq!(provider.calls, 1);
    }
}

#[test]
fn deadline_also_applies_to_first_use_and_drop_releases_the_clock() {
    let now = Rc::new(Cell::new(0));
    let mut provider = Fixture::default();
    drop(solve(&now));
    assert_eq!(Rc::strong_count(&now), 1);
    let mut response = solve(&now)
        .into_response(attempt(), endpoint(), &mut provider)
        .unwrap();
    drop(
        solve(&now)
            .into_response(attempt(), endpoint(), &mut provider)
            .unwrap(),
    );
    assert_eq!(Rc::strong_count(&now), 2);
    now.set(1501);
    assert_eq!(response.first(attempt(), endpoint()), Err(Failure::Timeout));
    assert_eq!(
        response.first(attempt(), endpoint()),
        Err(Failure::InvalidState)
    );
}

#[test]
fn base64_pads_only_the_final_partial_block() {
    for (input, expected) in [
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("fooba", "Zm9vYmE="),
    ] {
        let mut bytes = Vec::new();
        escaped_base64(&mut bytes, input.as_bytes());
        assert_eq!(bytes, expected.as_bytes());
    }
}

#[test]
fn der_integers_are_minimal_nonnegative_and_short_form() {
    let mut x = [0; 32];
    x[31] = 0x80;
    assert_eq!(
        omega(&x, &[0; 32]),
        [0x30, 14, 3, 2, 7, 0, 2, 1, 32, 2, 2, 0, 128, 2, 1, 0]
    );
    let both = omega(&[0xff; 32], &[0x80; 32]);
    assert_eq!(&both[..12], &[0x30, 77, 3, 2, 7, 0, 2, 1, 32, 2, 33, 0]);
    assert_eq!(&both[12..44], &[0xff; 32]);
    assert_eq!(&both[44..47], &[2, 33, 0]);
    assert_eq!(&both[47..], &[0x80; 32]);
}
