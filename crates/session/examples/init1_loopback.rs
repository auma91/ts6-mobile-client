//! Local synthetic peer for the pre-identity Init1 datagrams through step 4.
//! Both sockets bind only to IPv4 loopback. No flags, credentials or DNS.
#![forbid(unsafe_code)]

use std::{
    io::ErrorKind,
    net::UdpSocket,
    num::NonZeroU64,
    task::Poll,
    thread,
    time::{Duration, Instant},
};
use ts6_session::transport::{
    init1::{
        udp::{LoopbackAuthorization, UdpOpening},
        ClientBuild, DisposableProvider, DisposablePublic, MobileOs,
    },
    resolver::{Answer, DnsError, PlatformDns, Query, Resolver},
    Attempt, Failure,
};
#[derive(Clone)]
struct Timer(Instant);
impl ts6_session::ports::Clock for Timer {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}
struct NoDns;
impl PlatformDns for NoDns {
    type Handle = ();
    fn start(&mut self, _: &Query) -> Result<(), DnsError> {
        panic!("no DNS")
    }
    fn poll(&mut self, _: &mut ()) -> Poll<(Query, Answer)> {
        unreachable!()
    }
    fn draw(&mut self, _: u32) -> u32 {
        unreachable!()
    }
}

struct FixturePublic;
impl DisposableProvider for FixturePublic {
    fn fresh(&mut self) -> Option<DisposablePublic> {
        // Invented values for the wire fixture only.
        let mut x = [0; 32];
        let mut y = [0; 32];
        x[31] = 3;
        y[31] = 4;
        Some(DisposablePublic::new(x, y, [1; 10]))
    }
}

fn challenge() -> Vec<u8> {
    let mut packet = b"TS3INIT1\0\x65\x08\x03".to_vec();
    packet.extend([0; 63]);
    packet.push(4);
    packet.extend([0; 63]);
    packet.push(11);
    packet.extend(21u32.to_be_bytes());
    packet.extend([1; 100]);
    packet
}

fn expect_packet(server: &UdpSocket, source: std::net::SocketAddr, expected: &[u8]) {
    let mut buffer = [0; 600];
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match server.recv_from(&mut buffer) {
            Ok((len, sender)) => {
                assert_eq!(sender, source);
                assert_eq!(&buffer[..len], expected);
                return;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("expected a local step-4 packet: {error}"),
        }
    }
}

fn main() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let target = server.local_addr().unwrap();
    assert!(target.ip().is_loopback());
    let build =
        ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[3; 64], 0x06050403).unwrap();
    let mut resolver = Resolver::new(
        NonZeroU64::MIN,
        &target.to_string(),
        NoDns,
        Timer(Instant::now()),
        5000,
    )
    .unwrap();
    for i in 1u64..=30 {
        let attempt = Attempt {
            server: NonZeroU64::MIN,
            epoch: NonZeroU64::new(i).unwrap(),
        };
        let mut op = resolver.resolve(attempt, 5000).unwrap();
        assert_eq!(
            resolver.poll_resolution(&mut op),
            Poll::Ready(Ok((attempt, target)))
        );
        // Deterministic fixture nonce. A real adapter would use OS randomness.
        let random = (i as u32).to_be_bytes();
        let approved = LoopbackAuthorization::for_build(&build)
            .begin(&mut resolver, attempt, target, 120, random)
            .unwrap();
        let mut opening = UdpOpening::bind(approved).unwrap();
        let peer = opening.local_addr().unwrap();
        assert!(peer.ip().is_loopback());
        let mut buf = [0; 600];
        let mut echo = vec![i as u8; 16];
        echo.extend(random.into_iter().rev());
        let step3 = challenge();
        for pass in 0..=1 {
            let (n, sender) = loop {
                assert!(opening.poll(attempt, target).is_pending());
                match server.recv_from(&mut buf) {
                    Ok(packet) => break packet,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => panic!("local receive failed: {error}"),
                }
            };
            assert_eq!(sender, peer);
            assert_eq!(&buf[..13], b"TS3INIT1\0\x65\0\0\x08");
            assert_eq!(&buf[13..17], &[6, 5, 4, 3]);
            if pass == 0 {
                assert_eq!(n, 34);
                assert_eq!(buf[17], 0);
                assert_eq!(&buf[22..26], &random);
                let mut reply = b"TS3INIT1\0\x65\x08\x01".to_vec();
                reply.extend(&echo);
                server.send_to(&reply, peer).unwrap();
            } else {
                assert_eq!(n, 38);
                assert_eq!(buf[17], 2);
                assert_eq!(&buf[18..n], &echo);
                server.send_to(&step3, peer).unwrap();
            }
        }
        let handoff = loop {
            match opening.poll(attempt, target) {
                Poll::Pending => thread::sleep(Duration::from_millis(1)),
                Poll::Ready(result) => break result.unwrap(),
            }
        };
        assert_eq!(handoff.local_addr().unwrap(), peer);
        assert!(matches!(
            opening.poll(attempt, target),
            Poll::Ready(Err(Failure::InvalidState))
        ));
        let mut step4 = handoff.into_step4();
        let mut provider = FixturePublic;
        assert!(step4.poll(attempt, target, 20, &mut provider).is_pending());
        assert_eq!(
            server.recv_from(&mut buf).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );

        let mut issued = loop {
            match step4.poll(attempt, target, 1, &mut provider) {
                Poll::Pending => thread::sleep(Duration::from_millis(1)),
                Poll::Ready(result) => break result.unwrap(),
            }
        };
        assert_eq!(issued.local_addr().unwrap(), peer);

        let mut expected = b"TS3INIT1\0\x65\0\0\x08\x06\x05\x04\x03\x04".to_vec();
        expected.extend(&step3[12..]);
        expected.extend([0; 63]);
        expected.push(5); // 4^(2^21) mod 11
        expected.extend(b"clientinitiv alpha=AQEBAQEBAQEBAQ== omega=MA0DAgcAAgEgAgEDAgEE ot=1 ip=");
        expect_packet(&server, peer, &expected);

        assert!(!issued.poll_replay(attempt, target).unwrap());
        server.send_to(&step3, peer).unwrap();
        while !issued.poll_replay(attempt, target).unwrap() {
            thread::sleep(Duration::from_millis(1));
        }
        expect_packet(&server, peer, &expected);
    }
    println!("PASS: 30 synthetic IPv4 loopback exchanges matched step 4 and its exact replay on the original socket.");
}
