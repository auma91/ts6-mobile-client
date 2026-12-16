use super::*;
use crate::transport::resolver::{Answer, DnsError, PlatformDns, Query, Resolver};
use std::cell::Cell;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::task::Poll;

#[derive(Clone, Default)]
struct Time(Rc<Cell<u64>>);
impl Clock for Time {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}
struct NoDns;
impl PlatformDns for NoDns {
    type Handle = ();
    fn start(&mut self, _: &Query) -> Result<(), DnsError> {
        panic!("literal address must skip DNS")
    }
    fn poll(&mut self, _: &mut ()) -> Poll<(Query, Answer)> {
        unreachable!()
    }
    fn draw(&mut self, _: u32) -> u32 {
        unreachable!()
    }
}

fn attempt() -> Attempt {
    Attempt {
        server: NonZeroU64::new(14).unwrap(),
        epoch: NonZeroU64::new(8).unwrap(),
    }
}
fn address() -> SocketAddr {
    ([127, 0, 0, 1], 9987).into()
}

fn resolver(time: &Time) -> Resolver<NoDns, Time> {
    preview(time, address())
}

fn preview(time: &Time, endpoint: SocketAddr) -> Resolver<NoDns, Time> {
    let mut r = Resolver::new(
        attempt().server,
        &endpoint.to_string(),
        NoDns,
        time.clone(),
        30000,
    )
    .unwrap();
    let mut handle = r.resolve(attempt(), 1200).unwrap();
    assert_eq!(
        r.poll_resolution(&mut handle),
        Poll::Ready(Ok((attempt(), endpoint)))
    );
    r
}

fn test_build() -> ClientBuild<'static> {
    // Fictional test metadata, never a shipping build or an accepted signature.
    ClientBuild::loopback_fixture(MobileOs::Android, "Test 0.0", &[0x35; 64], 0x01020304).unwrap()
}

fn begin(time: &Time) -> Opening<Time> {
    resolver(time)
        .begin_init1(
            attempt().epoch,
            address(),
            &test_build(),
            0x05060708,
            [9, 10, 11, 12],
        )
        .unwrap()
}
fn cookie() -> Vec<u8> {
    let mut reply = b"TS3INIT1\x00\x65\x08\x01".to_vec();
    reply.extend(16..32);
    reply.extend([12, 11, 10, 9]);
    reply
}
fn challenge() -> Vec<u8> {
    let mut packet = b"TS3INIT1\x00\x65\x08\x03".to_vec();
    packet.extend([2; 64]);
    packet.extend([7; 64]);
    packet.extend(19u32.to_be_bytes());
    packet.extend([4; 100]);
    packet
}

#[test]
fn initial_round_trips_end_before_identity_and_do_not_imply_trust() {
    let clock = Time::default();
    let mut exchange = begin(&clock);
    let (destination, first) = exchange.outbound().unwrap().unwrap();
    assert_eq!(destination, address());
    let mut expected = b"TS3INIT1\x00\x65\x00\x00\x08".to_vec();
    expected.extend([1, 2, 3, 4, 0, 5, 6, 7, 8, 9, 10, 11, 12]);
    expected.extend([0; 8]);
    assert_eq!(first, expected);
    assert!(exchange.outbound().unwrap().is_none());
    assert!(exchange
        .receive(attempt(), address(), &cookie())
        .unwrap()
        .is_none());
    let (destination, second) = exchange.outbound().unwrap().unwrap();
    assert_eq!(destination, address());
    expected.truncate(17);
    expected.push(2);
    expected.extend(16..32);
    expected.extend([12, 11, 10, 9]);
    assert_eq!(second, expected);
    let work = exchange
        .receive(attempt(), address(), &challenge())
        .unwrap()
        .unwrap();
    assert_eq!(work.level, 19);
    assert_eq!(work.x, [2; 64]);
    assert_eq!(work.modulus, [7; 64]);
    assert_eq!(work.opaque, [4; 100]);
    assert_eq!(work.attempt, attempt());
    assert_eq!(work.endpoint, address());
    assert_eq!(work.deadline_ms, 1200);
    assert!(matches!(exchange.outbound(), Err(Failure::InvalidState)));
    assert!(matches!(
        exchange.receive(attempt(), address(), &challenge()),
        Err(Failure::InvalidState)
    ));
}

#[test]
fn only_the_current_approved_destination_and_epoch_can_start() {
    let time = Time::default();
    let mut r = resolver(&time);
    let mut start = |e, a| r.begin_init1(e, a, &test_build(), 100, [1; 4]);
    assert!(matches!(
        start(NonZeroU64::new(4).unwrap(), address()),
        Err(Failure::Stale)
    ));
    let other = SocketAddr::new(address().ip(), 9988);
    assert!(matches!(
        start(attempt().epoch, other),
        Err(Failure::Endpoint)
    ));
    assert!(start(attempt().epoch, address()).is_ok());
    assert!(matches!(
        start(attempt().epoch, address()),
        Err(Failure::Endpoint)
    ));
}

#[test]
fn non_loopback_opening_checks_the_executable_before_exposing_revision() {
    let endpoint = ([192, 0, 2, 27], 9987).into();
    for (platform, matches_host) in [
        (ClientPlatform::Windows, cfg!(target_os = "windows")),
        (ClientPlatform::Android, cfg!(target_os = "android")),
        (ClientPlatform::Ios, cfg!(target_os = "ios")),
    ] {
        let build = ClientBuild::new(platform, "Test 0.0", &[0x35; 64], 0x01020304).unwrap();
        let mut resolver = preview(&Time::default(), endpoint);
        let mut begin = |addr| resolver.begin_init1(attempt().epoch, addr, &build, 100, [1; 4]);
        assert!(matches!(begin(address()), Err(Failure::Endpoint)));
        let result = begin(endpoint);
        if matches_host {
            let mut opening = result.unwrap();
            let (dest, hello) = opening.outbound().unwrap().unwrap();
            assert_eq!(dest, endpoint);
            assert_eq!(&hello[13..17], &[1, 2, 3, 4]);
        } else {
            assert!(matches!(result, Err(Failure::InvalidState)));
        }
        assert!(matches!(begin(endpoint), Err(Failure::Endpoint)));
    }
}

#[test]
fn loopback_requires_an_explicit_fixture_for_foreign_metadata() {
    for (platform, matches_host) in [
        (ClientPlatform::Windows, cfg!(target_os = "windows")),
        (ClientPlatform::Android, cfg!(target_os = "android")),
        (ClientPlatform::Ios, cfg!(target_os = "ios")),
    ] {
        let ordinary = ClientBuild::new(platform, "Test 0.0", &[0x35; 64], 0x01020304).unwrap();
        let open = |endpoint, build: &ClientBuild<'_>| {
            preview(&Time::default(), endpoint).begin_init1(
                attempt().epoch,
                endpoint,
                build,
                100,
                [1; 4],
            )
        };
        assert_eq!(open(address(), &ordinary).is_ok(), matches_host);
        let fixture = ClientBuild::loopback_fixture(platform, "Test 0.0", &[0x35; 64], 0x01020304);
        if platform == ClientPlatform::Windows {
            assert!(matches!(fixture, Err(Failure::InvalidState)));
            continue;
        }
        let fixture = fixture.unwrap();
        assert!(open(address(), &fixture).is_ok());
        assert!(matches!(
            open(([192, 0, 2, 27], 9987).into(), &fixture),
            Err(Failure::InvalidState)
        ));
    }
}

#[test]
fn unsupported_executable_has_no_platform_fallback() {
    assert_eq!(ClientPlatform::for_target("linux"), None);
    assert_eq!(ClientPlatform::for_target("unknown"), None);
}

#[test]
fn require_explicit_metadata_without_a_desktop_fallback() {
    for (version, sign, revision) in [
        ("", &[1u8; 64][..], 1),
        (" \t", &[1; 64], 1),
        ("v\n2", &[1; 64], 1),
        ("v", &[1; 63], 1),
        ("v", &[1; 65], 1),
        ("v", &[0; 64], 1),
        ("v", &[1; 64], 0),
    ] {
        assert!(ClientBuild::new(MobileOs::Android, version, sign, revision).is_err());
        assert!(ClientBuild::new(ClientPlatform::Windows, version, sign, revision).is_err());
    }
    let build = ClientBuild::new(MobileOs::Ios, "Example", &[2; 64], 1).unwrap();
    assert_eq!(build.platform(), MobileOs::Ios);
    assert_eq!(build.version(), "Example");
    assert_eq!(build.signature(), &[2; 64]);
}

#[test]
fn reject_packets_outside_the_attempt_address_or_expected_stage() {
    let clock = Time::default();
    let mut exchange = begin(&clock);
    assert!(exchange
        .receive(attempt(), address(), &cookie())
        .unwrap()
        .is_none());
    let hello = exchange.outbound().unwrap().unwrap().1.to_vec();
    assert_eq!(hello.len(), 34);
    let stale = Attempt {
        epoch: NonZeroU64::new(7).unwrap(),
        ..attempt()
    };
    let wrong_server = Attempt {
        server: NonZeroU64::new(20).unwrap(),
        ..attempt()
    };
    let other = ([192, 0, 2, 28], 9987).into();
    let wrong_port = SocketAddr::new(address().ip(), 9990);
    for (owner, source) in [
        (stale, address()),
        (wrong_server, address()),
        (attempt(), other),
        (attempt(), wrong_port),
    ] {
        assert!(exchange
            .receive(owner, source, &cookie())
            .unwrap()
            .is_none());
        assert!(exchange.outbound().unwrap().is_none());
    }
    assert!(exchange
        .receive(attempt(), address(), &challenge())
        .unwrap()
        .is_none());
    exchange.receive(attempt(), address(), &cookie()).unwrap();
    assert!(exchange
        .receive(attempt(), address(), &challenge())
        .unwrap()
        .is_none());
    let reply = exchange.outbound().unwrap().unwrap().1.to_vec();
    assert_eq!(reply.len(), 38);
    assert!(exchange
        .receive(stale, address(), &challenge())
        .unwrap()
        .is_none());
    assert!(exchange
        .receive(attempt(), other, &challenge())
        .unwrap()
        .is_none());
    let mut late = cookie();
    late[13] ^= 1;
    exchange.receive(attempt(), address(), &late).unwrap();
    clock.0.set(1000);
    assert_eq!(exchange.outbound().unwrap().unwrap().1, reply);
    assert!(exchange
        .receive(attempt(), address(), &challenge())
        .unwrap()
        .is_some());
}

#[test]
fn malformed_packets_do_not_advance_or_reschedule() {
    let mut exchange = begin(&Time::default());
    exchange.outbound().unwrap().unwrap();
    for original in [cookie(), challenge()] {
        for len in 0..original.len() {
            assert!(exchange
                .receive(attempt(), address(), &original[..len])
                .unwrap()
                .is_none());
        }
        let mut oversized = original.clone();
        oversized.push(0);
        assert!(exchange
            .receive(attempt(), address(), &oversized)
            .unwrap()
            .is_none());
        for i in 0..12 {
            let mut bad = original.clone();
            // 0x80 alone on Init1 is the valid unencrypted flag.
            bad[i] ^= if i == 10 { 0x40 } else { 0x80 };
            assert!(exchange
                .receive(attempt(), address(), &bad)
                .unwrap()
                .is_none());
        }
        if original == cookie() {
            for i in 28..32 {
                let mut bad = original.clone();
                bad[i] ^= 1;
                exchange.receive(attempt(), address(), &bad).unwrap();
            }
            assert!(exchange.outbound().unwrap().is_none());
            exchange.receive(attempt(), address(), &original).unwrap();
            assert_eq!(exchange.outbound().unwrap().unwrap().1.len(), 38);
        } else {
            assert!(exchange
                .receive(attempt(), address(), &original)
                .unwrap()
                .is_some());
        }
    }
}

#[test]
fn retries_use_exact_bytes_and_the_original_deadline() {
    let time = Time::default();
    let mut exchange = begin(&time);
    let original = exchange.outbound().unwrap().unwrap().1.to_vec();
    time.0.set(999);
    assert!(exchange.outbound().unwrap().is_none());
    time.0.set(1000);
    assert_eq!(exchange.outbound().unwrap().unwrap().1, original);
    exchange.receive(attempt(), address(), &cookie()).unwrap();
    assert_eq!(exchange.outbound().unwrap().unwrap().1.len(), 38);
    time.0.set(1200);
    assert!(matches!(
        exchange.receive(attempt(), address(), &challenge()),
        Err(Failure::Timeout)
    ));
    assert!(matches!(exchange.outbound(), Err(Failure::InvalidState)));
}

#[test]
fn delayed_approval_does_not_reset_the_clock() {
    let time = Time::default();
    let mut r = resolver(&time);
    time.0.set(1199);
    let mut exchange = r
        .begin_init1(attempt().epoch, address(), &test_build(), 10, [1; 4])
        .unwrap();
    time.0.set(1200);
    assert!(matches!(exchange.outbound(), Err(Failure::Timeout)));
}

#[test]
fn excessive_work_retires_the_exchange_before_any_identity_step() {
    let mut exchange = begin(&Time::default());
    exchange.outbound().unwrap().unwrap();
    exchange.receive(attempt(), address(), &cookie()).unwrap();
    exchange.outbound().unwrap().unwrap();
    let mut too_high = challenge();
    too_high[140..144].copy_from_slice(&(MAX_LEVEL + 1).to_be_bytes());
    assert!(matches!(
        exchange.receive(attempt(), address(), &too_high),
        Err(Failure::Protocol)
    ));
    assert!(matches!(exchange.outbound(), Err(Failure::InvalidState)));
}

#[test]
fn unencrypted_init1_still_requires_the_exact_cookie_and_challenge() {
    let mut opening = begin(&Time::default());
    opening.outbound().unwrap().unwrap();
    let mut reply = cookie();
    reply[10] = 0x88;
    let mut bad_nonce = reply.clone();
    bad_nonce[31] ^= 1;
    let mut bad_flag = reply.clone();
    bad_flag[10] |= 0x20;
    for packet in [&bad_nonce[..], &bad_flag, &reply[..31]] {
        assert!(opening
            .receive(attempt(), address(), packet)
            .unwrap()
            .is_none());
        assert!(opening.outbound().unwrap().is_none());
    }
    let other = SocketAddr::new(address().ip(), 9988);
    assert!(opening.receive(attempt(), other, &reply).unwrap().is_none());
    assert!(opening.outbound().unwrap().is_none());
    opening.receive(attempt(), address(), &reply).unwrap();
    assert_eq!(opening.outbound().unwrap().unwrap().1[17], 2);
    let mut work = challenge();
    work[10] = 0x88;
    assert!(opening
        .receive(attempt(), address(), &work)
        .unwrap()
        .is_some());
}
