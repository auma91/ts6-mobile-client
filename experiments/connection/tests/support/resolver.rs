use super::DEADLINE;
use std::{cell::Cell, net::SocketAddr, task::Poll};
use ts6_session::{
    ports::Clock,
    transport::{
        resolver::{Answer, DnsError, PlatformDns, Query, Resolver},
        Attempt,
    },
};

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
