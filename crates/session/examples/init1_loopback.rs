//! Local synthetic peer for the two pre-identity Init1 round trips.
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
        ClientBuild, MobileOs,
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
fn main() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let target = server.local_addr().unwrap();
    assert!(target.ip().is_loopback());
    let build = ClientBuild::new(MobileOs::Android, "Fixture", &[3; 64], 0x06050403).unwrap();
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
        let mut buf = [0; 512];
        let mut echo = vec![i as u8; 16];
        echo.extend(random.into_iter().rev());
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
            let mut reply = b"TS3INIT1\0\x65\x08".to_vec();
            if pass == 0 {
                assert_eq!(n, 34);
                assert_eq!(buf[17], 0);
                assert_eq!(&buf[22..26], &random);
                reply.push(1);
                reply.extend(&echo);
            } else {
                assert_eq!(n, 38);
                assert_eq!(buf[17], 2);
                assert_eq!(&buf[18..n], &echo);
                reply.push(3);
                reply.extend([4; 64]);
                reply.extend([8; 64]);
                reply.extend(21u32.to_be_bytes());
                reply.extend([1; 100]);
            }
            server.send_to(&reply, peer).unwrap();
        }
        let mut handoff = loop {
            match opening.poll(attempt, target) {
                Poll::Pending => thread::sleep(Duration::from_millis(1)),
                Poll::Ready(result) => break result.unwrap(),
            }
        };
        assert_eq!(handoff.local_addr().unwrap(), peer);
        assert!(handoff.poll_puzzle(20).is_pending());
        assert!(matches!(handoff.poll_puzzle(1), Poll::Ready(Ok(_))));
        assert!(matches!(
            opening.poll(attempt, target),
            Poll::Ready(Err(Failure::InvalidState))
        ));
        assert_eq!(
            server.recv_from(&mut buf).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }
    println!("PASS: 30 local IPv4 UDP exchanges, synthetic peer, 120 datagrams. Each original socket stayed open through puzzle completion.");
}
