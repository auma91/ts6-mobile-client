use super::*;
use std::cell::Cell;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::task::Poll;

#[derive(Clone, Default)]
struct Time {
    now: Rc<Cell<u64>>,
    tick: Rc<Cell<u64>>,
}

impl Clock for Time {
    fn now_ms(&self) -> u64 {
        let now = self.now.get();
        self.now.set(now + self.tick.get());
        now
    }
}

fn small(n: u128) -> [u8; 64] {
    let mut field = [0; 64];
    field[48..].copy_from_slice(&n.to_be_bytes());
    field
}

fn receive(
    time: &Time,
    x: [u8; 64],
    n: [u8; 64],
    level: u32,
) -> Result<(Opening<Time>, Challenge), Failure> {
    let attempt = Attempt {
        server: NonZeroU64::new(23).unwrap(),
        epoch: NonZeroU64::new(9).unwrap(),
    };
    let source = ([127, 0, 0, 1], 9987).into();
    let build = ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[7; 64], 1)?;
    let mut opening = Opening::new(time.clone(), attempt, source, 500, &build, 1, [2; 4])?;
    opening.outbound()?.unwrap();
    let mut cookie = SERVER_HEADER.to_vec();
    cookie.push(1);
    cookie.extend([2; 20]);
    opening.receive(attempt, source, &cookie)?;
    opening.outbound()?.unwrap();
    let mut packet = SERVER_HEADER.to_vec();
    packet.push(3);
    packet.extend(x);
    packet.extend(n);
    packet.extend(level.to_be_bytes());
    packet.extend([0x5a; 100]);
    let challenge = opening.receive(attempt, source, &packet)?.unwrap();
    Ok((opening, challenge))
}

fn start(time: &Time, x: [u8; 64], n: [u8; 64], level: u32) -> Puzzle<Time> {
    let (opening, challenge) = receive(time, x, n, level).unwrap();
    opening.into_puzzle(challenge).unwrap()
}

fn finish(puzzle: &mut Puzzle<Time>, budget: u32) -> (Challenge, [u8; 64]) {
    let Poll::Ready(Ok(solved)) = puzzle.poll(budget) else {
        panic!("expected a solved challenge")
    };
    solved.into_parts()
}

#[test]
fn reject_zero_modulus_even_at_zero_and_excessive_levels() {
    for (n, level) in [(0, 0), (0, 1), (1, MAX_LEVEL + 1), (1, u32::MAX)] {
        assert!(matches!(
            receive(&Time::default(), small(2), small(n), level),
            Err(Failure::Protocol)
        ));
    }
}

#[test]
fn reject_retagging_or_replacing_received_fields_at_handoff() {
    let reject = |change: fn(&mut Challenge), error| {
        let (opening, mut c) = receive(&Time::default(), small(7), small(5), 2).unwrap();
        change(&mut c);
        assert!(matches!(opening.into_puzzle(c), Err(e) if e == error));
    };
    reject(|c| c.attempt.server = NonZeroU64::MIN, Failure::Stale);
    reject(|c| c.attempt.epoch = NonZeroU64::MIN, Failure::Stale);
    reject(|c| c.endpoint.set_port(9988), Failure::Endpoint);
    reject(|c| c.deadline_ms += 1, Failure::Stale);
    reject(|c| c.level = MAX_LEVEL + 1, Failure::Protocol);
    reject(|c| c.modulus = [0; 64], Failure::Protocol);
    reject(|c| c.x[0] ^= 1, Failure::Protocol);
    reject(|c| c.modulus[63] ^= 1, Failure::Protocol);
    reject(|c| c.level += 1, Failure::Protocol);
    reject(|c| c.opaque[99] ^= 1, Failure::Protocol);
}

#[test]
fn no_puzzle_before_receiving_a_challenge() {
    let (_, c) = receive(&Time::default(), small(7), small(5), 2).unwrap();
    let build = ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[7; 64], 1).unwrap();
    let fresh = Opening::new(
        Time::default(),
        c.attempt,
        c.endpoint,
        c.deadline_ms,
        &build,
        1,
        [2; 4],
    )
    .unwrap();
    assert!(matches!(fresh.into_puzzle(c), Err(Failure::InvalidState)));
}

#[test]
fn carries_and_normalization_across_all_modulus_widths() {
    // n = 2^bits - 1, x = n - 1. The first square is 1 modulo n.
    for bits in 2..=512 {
        let mut n = [0u8; 64];
        for bit in 0..bits {
            n[63 - bit / 8] |= 1 << (bit % 8);
        }
        let mut x = n;
        x[63] -= 1;
        let mut puzzle = start(&Time::default(), x, n, 1);
        assert_eq!(finish(&mut puzzle, 1).1, small(1), "width {bits}");
    }
}

#[test]
fn zero_level_preserves_unreduced_input_and_binding_once() {
    let mut puzzle = start(&Time::default(), [0xff; 64], small(1), 0);
    let (c, answer) = finish(&mut puzzle, 0);
    assert_eq!(c.attempt.server.get(), 23);
    assert_eq!(c.attempt.epoch.get(), 9);
    assert_eq!(c.endpoint, SocketAddr::from(([127, 0, 0, 1], 9987)));
    assert_eq!(c.deadline_ms, 500);
    assert_eq!(c.x, [0xff; 64]);
    assert_eq!(c.modulus, small(1));
    assert_eq!(c.level, 0);
    assert_eq!(c.opaque, [0x5a; 100]);
    assert_eq!(answer, c.x);
    assert!(matches!(
        puzzle.poll(1),
        Poll::Ready(Err(Failure::InvalidState))
    ));
}

#[test]
fn exact_rounds_even_moduli_and_big_endian_padding() {
    let max_word = u128::from(u64::MAX);
    for (x, n, level, expected) in [
        (0, 7, 3, 0),
        (7, 1, 1, 0),
        (11, 11, 1, 0),
        (13, 10, 1, 9),
        (13, 10, 2, 1),
        (3, 257, 3, 136),
        (256, 65537, 1, 65536),
        (max_word, max_word - 1, 1, 1),
    ] {
        let mut puzzle = start(&Time::default(), small(x), small(n), level);
        assert_eq!(finish(&mut puzzle, level).1, small(expected));
    }
    let mut puzzle = start(&Time::default(), [0xff; 64], small(256), 1);
    assert_eq!(finish(&mut puzzle, 1).1, small(1));
}

#[test]
fn quotient_estimate_can_require_both_corrections() {
    let x = small(0xffff_ffff_ffff_fffe_fff9_7247_4538_ef35);
    let n = small(0x8000_0000_0000_0000_ffff_ffff_ffff_ffff);
    let mut puzzle = start(&Time::default(), x, n, 1);
    // Python pow(x, 2, n). The middle quotient digit is overestimated by two.
    assert_eq!(
        finish(&mut puzzle, 1).1,
        small(0x0027_527f_53c8_2905_1857_6a1f_2d97_bde3)
    );
}

#[test]
fn budget_is_cooperative_even_for_a_huge_request() {
    let mut puzzle = start(&Time::default(), small(3), small(7), 67);
    assert!(puzzle.poll(0).is_pending());
    assert!(puzzle.poll(u32::MAX).is_pending());
    assert!(puzzle.poll(2).is_pending());
    let (c, answer) = finish(&mut puzzle, 1);
    assert_eq!(c.level, 67);
    assert_eq!(answer, small(2));
    assert!(matches!(
        puzzle.poll(1),
        Poll::Ready(Err(Failure::InvalidState))
    ));
}

#[test]
fn deadline_applies_before_between_and_after_slices() {
    let time = Time::default();
    let (opening, c) = receive(&time, small(1), small(3), 0).unwrap();
    let mut zero = start(&time, small(1), small(3), 0);
    let mut partial = start(&time, small(1), small(3), 2);
    assert!(partial.poll(1).is_pending());
    time.now.set(500);
    assert!(matches!(opening.into_puzzle(c), Err(Failure::Timeout)));
    for puzzle in [&mut zero, &mut partial] {
        assert!(matches!(puzzle.poll(1), Poll::Ready(Err(Failure::Timeout))));
        assert!(matches!(
            puzzle.poll(1),
            Poll::Ready(Err(Failure::InvalidState))
        ));
    }
    time.now.set(499);
    let mut final_round = start(&time, small(1), small(3), 1);
    time.tick.set(1);
    assert!(matches!(
        final_round.poll(1),
        Poll::Ready(Err(Failure::Timeout))
    ));
}

#[test]
fn dropping_max_level_work_releases_the_clock() {
    let time = Time::default();
    {
        let mut puzzle = start(&time, [0xff; 64], [0xfe; 64], MAX_LEVEL);
        assert!(puzzle.poll(1).is_pending());
        assert_eq!(Rc::strong_count(&time.now), 2);
    }
    assert_eq!(Rc::strong_count(&time.now), 1);
}

fn hex(text: &str) -> [u8; 64] {
    assert_eq!(text.len(), 128);
    std::array::from_fn(|i| u8::from_str_radix(&text[i * 2..][..2], 16).unwrap())
}

#[test]
fn synthetic_python_pow_vectors() {
    // Python: pow(int.from_bytes(x,'big'), 1 << level, int.from_bytes(n,'big')).to_bytes(64,'big')
    let x = std::array::from_fn(|i| (37 * i + 231) as u8);
    let even = std::array::from_fn(|i| (71 * i + 169) as u8);
    let mut odd = even;
    odd[63] += 1;
    let mut shifted = even;
    shifted[0] = 1;
    let mut short = even;
    short[..21].fill(0);
    for (n, level, expected) in [
        (
            even,
            137,
            concat!(
                "2ef4e8490930653a07f79c20e99859cbc2f5ad97d53e0d59dd99853c4a9c46aa",
                "34a05cccfc6ba3bb3b6617a473567db8038498d831fd8dbc11b48208730e4bb8"
            ),
        ),
        (
            odd,
            257,
            concat!(
                "658635ea07a99e379a7e739dc6ddc68b84acc1f1da28888ed7bfdf50ad7fab6e",
                "7de1160fd1a764ee58bcdecf77f39ebbb8e632949a034c83cc5aacce04c3934d"
            ),
        ),
        (
            shifted,
            19,
            concat!(
                "01c7c8101d7dee8c348a3ffc114a45457f6ac05c5ffdc3fc8a489ef755e2be3f",
                "409c4a95b049458c74f5306c29bf7f351d30a419bc488ae0a4b8e486b4419140"
            ),
        ),
        (
            short,
            32,
            concat!(
                "000000000000000000000000000000000000000000063f2728fec2347da179b6",
                "a7fe057713702f5c1f33f049a120d63f00c84872956afa6028fe0bab5951e72c"
            ),
        ),
    ] {
        let mut puzzle = start(&Time::default(), x, n, level);
        for _ in 0..(level - 1) / 13 {
            assert!(puzzle.poll(13).is_pending());
        }
        let (c, answer) = finish(&mut puzzle, 13);
        assert_eq!(c.x, x);
        assert_eq!(c.modulus, n);
        assert_eq!(answer, hex(expected));
    }
}
