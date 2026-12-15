use super::step4::{Issued, Step4};
use super::*;
use crate::transport::init1::{DisposableProvider, DisposablePublic, MobileOs, RETRY_MS};
use crate::transport::resolver::{Answer, DnsError, Query};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::rc::Rc;

mod connected;

pub(super) const ATTEMPT: Attempt = Attempt {
    server: NonZeroU64::MIN,
    epoch: NonZeroU64::MIN,
};
pub(super) const ENDPOINT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9987);
pub(super) const WRONG_PORT: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9988);
pub(super) const DEADLINE: u64 = 5000;
const NONCE: [u8; 4] = [1, 2, 3, 4];

#[derive(Clone, Default)]
pub(super) struct Time(pub(super) Rc<Cell<u64>>, pub(super) Rc<Cell<u64>>);

impl Clock for Time {
    fn now_ms(&self) -> u64 {
        let now = self.0.get();
        self.0.set(now.saturating_add(self.1.get()));
        now
    }
}

struct NoDns;

impl PlatformDns for NoDns {
    type Handle = ();

    fn start(&mut self, _: &Query) -> Result<(), DnsError> {
        panic!("literal route must never use DNS")
    }

    fn poll(&mut self, _: &mut ()) -> Poll<(Query, Answer)> {
        unreachable!()
    }

    fn draw(&mut self, _: u32) -> u32 {
        unreachable!()
    }
}

#[derive(Default)]
pub(super) struct Io {
    local: Option<SocketAddr>,
    pub(super) peer: Option<SocketAddr>,
    peer_after_receive: Option<SocketAddr>,
    nonblocking: bool,
    pub(super) sends: Vec<(Vec<u8>, SocketAddr)>,
    pub(super) send_outcomes: VecDeque<io::Result<usize>>,
    pub(super) incoming: VecDeque<io::Result<(Vec<u8>, SocketAddr)>>,
    pub(super) receives: usize,
    pub(super) advance_time_on_receive: Option<(Time, u64)>,
    pub(super) advance_time_on_send: Option<(Time, u64)>,
    pub(super) dropped: bool,
}

pub(super) struct FakeSocket(Rc<RefCell<Io>>);

impl FakeSocket {
    fn record_send(&self, payload: &[u8], endpoint: SocketAddr) -> io::Result<usize> {
        let mut io = self.0.borrow_mut();
        io.sends.push((payload.to_vec(), endpoint));
        if let Some((time, now)) = io.advance_time_on_send.take() {
            time.0.set(now);
        }
        io.send_outcomes.pop_front().unwrap_or(Ok(payload.len()))
    }
}

impl Datagram for FakeSocket {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0
            .borrow()
            .local
            .ok_or(ErrorKind::AddrNotAvailable.into())
    }

    fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.borrow().peer.ok_or(ErrorKind::NotConnected.into())
    }

    fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.0.borrow_mut().nonblocking = nonblocking;
        Ok(())
    }

    fn send(&mut self, payload: &[u8]) -> io::Result<usize> {
        assert!(self.0.borrow().nonblocking);
        self.record_send(payload, self.peer_addr()?)
    }

    fn send_to(&mut self, payload: &[u8], endpoint: SocketAddr) -> io::Result<usize> {
        assert!(
            self.0.borrow().peer.is_none(),
            "send_to on connected socket"
        );
        self.record_send(payload, endpoint)
    }

    fn recv_from(&mut self, buffer: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        let mut io = self.0.borrow_mut();
        io.receives += 1;
        if let Some(peer) = io.peer_after_receive.take() {
            io.peer = Some(peer);
        }
        if let Some((time, now)) = io.advance_time_on_receive.take() {
            time.0.set(now);
        }
        let (packet, source) = io
            .incoming
            .pop_front()
            .unwrap_or(Err(ErrorKind::WouldBlock.into()))?;
        buffer[..packet.len()].copy_from_slice(&packet);
        Ok((packet.len(), source))
    }
}

impl Drop for FakeSocket {
    fn drop(&mut self) {
        self.0.borrow_mut().dropped = true;
    }
}

fn resolver(time: &Time) -> Resolver<NoDns, Time> {
    Resolver::new(
        ATTEMPT.server,
        &ENDPOINT.to_string(),
        NoDns,
        time.clone(),
        DEADLINE,
    )
    .unwrap()
}

fn resolve(resolver: &mut Resolver<NoDns, Time>) {
    let mut resolution = resolver.resolve(ATTEMPT, DEADLINE).unwrap();
    assert_eq!(
        resolver.poll_resolution(&mut resolution),
        Poll::Ready(Ok((ATTEMPT, ENDPOINT)))
    );
}

pub(super) struct Fixture {
    pub(super) time: Time,
    pub(super) io: Rc<RefCell<Io>>,
    active: Option<Exchange<Time, FakeSocket>>,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let time = Time::default();
        let io = Rc::new(RefCell::new(Io::default()));
        let mut resolver = resolver(&time);
        resolve(&mut resolver);
        let build =
            ClientBuild::loopback_fixture(MobileOs::Android, "Fixture", &[3; 64], 0x06050403)
                .unwrap();
        let approved = LoopbackAuthorization::for_build(&build)
            .begin(&mut resolver, ATTEMPT, ENDPOINT, 120, NONCE)
            .unwrap();
        let exchange = Exchange::new(approved.opening, FakeSocket(io.clone()), Mode::Loopback);
        Self {
            time,
            io,
            active: Some(exchange),
        }
    }

    fn poll(&mut self) -> Poll<Result<PuzzleExchange<Time, FakeSocket>, Failure>> {
        Exchange::poll(&mut self.active, ATTEMPT, ENDPOINT)
    }

    pub(super) fn queue(&self, packet: Vec<u8>, from: SocketAddr) {
        self.io.borrow_mut().incoming.push_back(Ok((packet, from)));
    }

    fn handoff(&mut self, packet: Vec<u8>) -> PuzzleExchange<Time, FakeSocket> {
        assert!(self.poll().is_pending());
        self.queue(cookie(), ENDPOINT);
        assert!(self.poll().is_pending());
        assert!(self.poll().is_pending());
        self.queue(packet, ENDPOINT);
        let Poll::Ready(Ok(exchange)) = self.poll() else {
            panic!("expected puzzle handoff");
        };
        exchange
    }
}

pub(super) fn cookie() -> Vec<u8> {
    let mut packet = SERVER_HEADER.to_vec();
    packet.push(1);
    packet.extend([7; 16]);
    packet.extend(NONCE.into_iter().rev());
    packet
}

pub(super) fn challenge() -> Vec<u8> {
    let mut packet = SERVER_HEADER.to_vec();
    packet.push(3);
    packet.extend([4; 64]);
    packet.extend([8; 64]);
    packet.extend(1u32.to_be_bytes());
    packet.extend([5; 100]);
    packet
}

#[test]
fn authorization_uses_exact_build_and_one_use_approved_route() {
    let mut resolver = resolver(&Time::default());
    let build =
        ClientBuild::loopback_fixture(MobileOs::Ios, "Fixture", &[9; 64], 0x01020304).unwrap();
    assert!(matches!(
        LoopbackAuthorization::for_build(&build).begin(
            &mut resolver,
            ATTEMPT,
            ENDPOINT,
            120,
            NONCE
        ),
        Err(Failure::Stale)
    ));
    resolve(&mut resolver);
    for invalid in [
        WRONG_PORT,
        ([127, 0, 0, 1], 0).into(),
        ([0, 0, 0, 0], 9987).into(),
    ] {
        assert!(matches!(
            LoopbackAuthorization::for_build(&build).begin(
                &mut resolver,
                ATTEMPT,
                invalid,
                120,
                NONCE
            ),
            Err(Failure::Endpoint)
        ));
    }
    let approved = LoopbackAuthorization::for_build(&build)
        .begin(&mut resolver, ATTEMPT, ENDPOINT, 120, NONCE)
        .unwrap();
    assert_eq!(&approved.opening.bytes[13..17], &[1, 2, 3, 4]);
    assert!(matches!(
        LoopbackAuthorization::for_build(&build).begin(
            &mut resolver,
            ATTEMPT,
            ENDPOINT,
            120,
            NONCE
        ),
        Err(Failure::Endpoint)
    ));
    assert_eq!(loopback_bind(ENDPOINT), Ok(([127, 0, 0, 1], 0).into()));
    let v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 9987);
    assert_eq!(
        loopback_bind(v6),
        Ok(SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 0))
    );
}

#[test]
fn wrong_server_same_epoch_leaves_the_preview_available() {
    let mut resolver = resolver(&Time::default());
    resolve(&mut resolver);
    let build = ClientBuild::loopback_fixture(MobileOs::Ios, "Fixture", &[9; 64], 1).unwrap();
    let wrong_server = Attempt {
        server: NonZeroU64::new(2).unwrap(),
        ..ATTEMPT
    };
    assert!(matches!(
        LoopbackAuthorization::for_build(&build).begin(
            &mut resolver,
            wrong_server,
            ENDPOINT,
            120,
            NONCE,
        ),
        Err(Failure::Stale)
    ));
    assert!(LoopbackAuthorization::for_build(&build)
        .begin(&mut resolver, ATTEMPT, ENDPOINT, 120, NONCE)
        .is_ok());
}

#[test]
fn drops_cookie_queued_before_the_first_hello() {
    let mut fixture = Fixture::new();
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends.len(), 1);
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends[1].0[17], 2);
}

#[test]
fn drains_challenge_queued_with_the_cookie_before_the_first_echo() {
    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    fixture.queue(cookie(), ENDPOINT);
    fixture.queue(challenge(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends[1].0[17], 2);
    fixture.queue(challenge(), ENDPOINT);
    assert!(matches!(fixture.poll(), Poll::Ready(Ok(_))));
}

#[test]
fn drains_again_after_an_unsent_first_echo() {
    for error in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut fixture = Fixture::new();
        assert!(fixture.poll().is_pending());
        fixture.queue(cookie(), ENDPOINT);
        assert!(fixture.poll().is_pending());
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(error.into()));
        assert!(fixture.poll().is_pending());
        fixture.queue(challenge(), ENDPOINT);
        assert!(fixture.poll().is_pending(), "unsent echo: {error:?}");
        fixture.queue(challenge(), ENDPOINT);
        assert!(matches!(fixture.poll(), Poll::Ready(Ok(_))));
    }
}

#[test]
fn filters_packets_and_hands_off_the_same_socket_with_puzzle() {
    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    fixture.queue(cookie(), WRONG_PORT);
    let mut wrong_nonce = cookie();
    *wrong_nonce.last_mut().unwrap() ^= 1;
    fixture.queue(wrong_nonce, ENDPOINT);
    fixture.queue(challenge(), ENDPOINT);
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends.len(), 1);
    assert!(fixture.poll().is_pending());

    fixture.queue(challenge(), WRONG_PORT);
    fixture.queue(cookie(), ENDPOINT);
    let mut oversized = challenge();
    oversized.resize(65_507, 0);
    fixture.queue(oversized, ENDPOINT);
    assert!(fixture.poll().is_pending());
    fixture.queue(challenge(), ENDPOINT);
    let Poll::Ready(Ok(PuzzleExchange { bound, mut puzzle })) = fixture.poll() else {
        panic!("expected a complete challenge")
    };
    assert!(Rc::ptr_eq(&bound.socket.0, &fixture.io));
    assert!(!fixture.io.borrow().dropped);
    assert!(puzzle.poll(0).is_pending());
    assert!(matches!(puzzle.poll(1), Poll::Ready(Ok(_))));
    assert!(matches!(
        fixture.poll(),
        Poll::Ready(Err(Failure::InvalidState))
    ));
    let io = fixture.io.borrow();
    assert_eq!(
        io.sends
            .iter()
            .map(|(bytes, addr)| (bytes[17], *addr))
            .collect::<Vec<_>>(),
        [(0, ENDPOINT), (2, ENDPOINT)]
    );
    assert_eq!(io.sends[1].0[18..], cookie()[12..]);
    drop(io);
    drop(bound);
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn bounds_each_poll_and_retries_only_the_current_step_until_the_original_deadline() {
    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    fixture.time.0.set(RETRY_MS - 1);
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends.len(), 1);
    fixture.time.0.set(RETRY_MS);
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends.len(), 2);

    let previous_receives = fixture.io.borrow().receives;
    for _ in 0..=MAX_RECEIVES_PER_POLL {
        fixture.queue(vec![], ENDPOINT);
    }
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert_eq!(
        fixture.io.borrow().receives - previous_receives,
        MAX_RECEIVES_PER_POLL
    );
    assert_eq!(fixture.io.borrow().incoming.len(), 2);
    assert!(fixture.poll().is_pending());
    assert!(fixture.poll().is_pending());
    fixture.time.0.set(2 * RETRY_MS - 1);
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends.len(), 3);
    fixture.time.0.set(2 * RETRY_MS);
    assert!(fixture.poll().is_pending());
    {
        let io = fixture.io.borrow();
        assert_eq!(io.sends.len(), 4);
        assert_eq!(io.sends[0], io.sends[1]);
        assert_eq!(io.sends[2], io.sends[3]);
        assert_eq!((io.sends[0].0[17], io.sends[2].0[17]), (0, 2));
    }
    fixture.time.0.set(DEADLINE);
    assert!(matches!(fixture.poll(), Poll::Ready(Err(Failure::Timeout))));
    assert_eq!(fixture.io.borrow().sends.len(), 4);
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn drains_again_after_an_unsent_first_hello() {
    for error in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut fixture = Fixture::new();
        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(error.into()));
        assert!(fixture.poll().is_pending());
        fixture.queue(cookie(), ENDPOINT);
        assert!(fixture.poll().is_pending());
        assert!(fixture.poll().is_pending());
        {
            let io = fixture.io.borrow();
            assert_eq!(io.sends.len(), 2);
            assert_eq!(io.sends[0], io.sends[1]);
        }
        fixture.queue(cookie(), ENDPOINT);
        assert!(fixture.poll().is_pending());
        assert!(fixture.poll().is_pending());
        assert_eq!(fixture.io.borrow().sends[2].0[17], 2);
    }
}

#[test]
fn first_sends_wait_for_an_empty_queue_within_the_receive_budget() {
    for step in [0, 2] {
        let mut fixture = Fixture::new();
        if step == 2 {
            assert!(fixture.poll().is_pending());
            fixture.queue(cookie(), ENDPOINT);
            assert!(fixture.poll().is_pending());
        }
        let previous_sends = fixture.io.borrow().sends.len();
        let previous_receives = fixture.io.borrow().receives;
        for _ in 0..=MAX_RECEIVES_PER_POLL {
            fixture.queue(vec![], ENDPOINT);
        }
        assert!(fixture.poll().is_pending());
        {
            let io = fixture.io.borrow();
            assert_eq!(io.sends.len(), previous_sends);
            assert_eq!(io.receives - previous_receives, MAX_RECEIVES_PER_POLL);
            assert_eq!(io.incoming.len(), 1);
        }
        assert!(fixture.poll().is_pending());
        assert_eq!(fixture.io.borrow().sends[previous_sends].0[17], step);
    }
}

#[test]
fn expiry_during_the_receive_call_prevents_first_send_or_handoff() {
    for send_echo in [false, true] {
        let mut fixture = Fixture::new();
        if send_echo {
            assert!(fixture.poll().is_pending());
            fixture.queue(cookie(), ENDPOINT);
            assert!(fixture.poll().is_pending());
            assert!(fixture.poll().is_pending());
            fixture.queue(challenge(), ENDPOINT);
        }
        let previous_sends = fixture.io.borrow().sends.len();
        fixture.io.borrow_mut().advance_time_on_receive = Some((fixture.time.clone(), DEADLINE));
        assert!(matches!(fixture.poll(), Poll::Ready(Err(Failure::Timeout))));
        let io = fixture.io.borrow();
        assert_eq!(io.sends.len(), previous_sends);
        assert!(io.dropped);
    }
}

#[test]
fn handles_legitimate_replies_queued_when_the_retry_comes_due() {
    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    fixture.time.0.set(RETRY_MS);
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert_eq!(fixture.io.borrow().sends.len(), 1);
    assert!(fixture.poll().is_pending());
    fixture.time.0.set(2 * RETRY_MS);
    fixture.queue(challenge(), ENDPOINT);
    assert!(matches!(fixture.poll(), Poll::Ready(Ok(_))));
    let io = fixture.io.borrow();
    assert_eq!(io.sends.len(), 2);
    assert_eq!((io.sends[0].0[17], io.sends[1].0[17]), (0, 2));
}

#[test]
fn cancellation_and_scope_errors_release_the_port_before_more_io() {
    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    drop(fixture.active.take());
    assert!(fixture.io.borrow().dropped);
    assert!(matches!(
        fixture.poll(),
        Poll::Ready(Err(Failure::InvalidState))
    ));

    let next_epoch = Attempt {
        epoch: NonZeroU64::new(2).unwrap(),
        ..ATTEMPT
    };
    let other_server = Attempt {
        server: NonZeroU64::new(2).unwrap(),
        ..ATTEMPT
    };
    for (attempt, endpoint, failure) in [
        (next_epoch, ENDPOINT, Failure::Stale),
        (other_server, ENDPOINT, Failure::Stale),
        (ATTEMPT, WRONG_PORT, Failure::Endpoint),
    ] {
        let mut fixture = Fixture::new();
        assert!(
            matches!(Exchange::poll(&mut fixture.active, attempt, endpoint), Poll::Ready(Err(e)) if e == failure)
        );
        let io = fixture.io.borrow();
        assert!(io.dropped);
        assert!(io.sends.is_empty());
        assert_eq!(io.receives, 0);
    }
}

#[test]
fn failed_io_or_invalid_challenge_closes_the_port() {
    let mut fixture = Fixture::new();
    fixture.io.borrow_mut().send_outcomes.push_back(Ok(1));
    assert!(matches!(fixture.poll(), Poll::Ready(Err(Failure::Lost))));
    assert!(fixture.io.borrow().dropped);

    let mut fixture = Fixture::new();
    fixture
        .io
        .borrow_mut()
        .incoming
        .push_back(Err(ErrorKind::ConnectionReset.into()));
    assert!(matches!(fixture.poll(), Poll::Ready(Err(Failure::Lost))));
    assert!(fixture.io.borrow().dropped);

    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    assert!(fixture.poll().is_pending());
    let mut malformed = challenge();
    malformed[SERVER_HEADER.len() + 1 + 64..SERVER_HEADER.len() + 1 + 128].fill(0);
    fixture.queue(malformed, ENDPOINT);
    assert!(matches!(
        fixture.poll(),
        Poll::Ready(Err(Failure::Protocol))
    ));
    assert!(fixture.io.borrow().dropped);
}

#[test]
fn puzzle_preserves_the_same_deadline_after_handoff() {
    let mut fixture = Fixture::new();
    assert!(fixture.poll().is_pending());
    fixture.queue(cookie(), ENDPOINT);
    assert!(fixture.poll().is_pending());
    fixture.time.0.set(DEADLINE - 1);
    assert!(fixture.poll().is_pending());
    fixture.queue(challenge(), ENDPOINT);
    let Poll::Ready(Ok(PuzzleExchange { bound, mut puzzle })) = fixture.poll() else {
        panic!("expected timely handoff")
    };
    fixture.time.0.set(DEADLINE);
    assert!(matches!(puzzle.poll(1), Poll::Ready(Err(Failure::Timeout))));
    drop(bound);
    assert!(fixture.io.borrow().dropped);
}

#[derive(Default)]
struct PublicInputs {
    calls: usize,
    expire: Option<Time>,
}

impl DisposableProvider for PublicInputs {
    fn fresh(&mut self) -> Option<DisposablePublic> {
        self.calls += 1;
        if let Some(time) = &self.expire {
            time.0.set(DEADLINE);
        }
        Some(DisposablePublic::new([1; 32], [2; 32], [3; 10]))
    }
}

pub(super) fn issue(fixture: &mut Fixture) -> Option<Issued<Time, FakeSocket>> {
    let mut active = Some(Step4::new(fixture.handoff(challenge())));
    let Poll::Ready(Ok(issued)) = Step4::poll(
        &mut active,
        ATTEMPT,
        ENDPOINT,
        1,
        &mut PublicInputs::default(),
    ) else {
        panic!("expected step 4 on the original socket");
    };
    Some(issued)
}

#[test]
fn step_four_uses_only_the_puzzle_owned_by_each_socket() {
    let mut first = Fixture::new();
    let mut second = Fixture::new();
    let original = challenge();
    let mut other = original.clone();
    *other.last_mut().unwrap() ^= 1;
    let mut first = (first.handoff(original.clone()), first.io);
    let mut active = Some(Step4::new(second.handoff(other.clone())));
    let Poll::Ready(Ok(_foreign_solution)) = first.0.puzzle.poll(1) else {
        panic!("expected the no-send solution from the first exchange");
    };

    let mut provider = PublicInputs::default();
    assert!(Step4::poll(&mut active, ATTEMPT, ENDPOINT, 0, &mut provider).is_pending());
    assert_eq!(provider.calls, 0);
    let Poll::Ready(Ok(issued)) = Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider)
    else {
        panic!("expected step 4 from the second exchange");
    };
    assert_eq!(provider.calls, 1);
    assert!(!second.io.borrow().dropped);
    assert_eq!(first.1.borrow().sends.len(), 2);
    let (bytes, destination) = second.io.borrow().sends[2].clone();
    assert_eq!(destination, ENDPOINT);
    assert_eq!(&bytes[..18], b"TS3INIT1\0\x65\0\0\x08\x06\x05\x04\x03\x04");
    assert_eq!(&bytes[18..18 + CHALLENGE_LEN], &other[12..]);

    // Completing the no-send API consumes its solution. Opting in afterward
    // cannot reuse it or obtain another one from the original puzzle.
    let mut active = Some(Step4::new(first.0));
    assert!(matches!(
        Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider),
        Poll::Ready(Err(Failure::InvalidState))
    ));
    assert_eq!(provider.calls, 1);
    assert!(first.1.borrow().dropped);
    drop(issued);
    assert!(second.io.borrow().dropped);
}

#[test]
fn first_step_four_drains_again_after_backpressure_or_interrupt() {
    for error in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
        let mut fixture = Fixture::new();
        let mut active = Some(Step4::new(fixture.handoff(challenge())));
        let mut provider = PublicInputs::default();
        for _ in 0..MAX_RECEIVES_PER_POLL {
            fixture.queue(challenge(), ENDPOINT);
        }
        let old_receives = fixture.io.borrow().receives;
        assert!(Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider).is_pending());
        assert_eq!(
            fixture.io.borrow().receives - old_receives,
            MAX_RECEIVES_PER_POLL
        );
        assert_eq!(fixture.io.borrow().sends.len(), 2);

        fixture
            .io
            .borrow_mut()
            .send_outcomes
            .push_back(Err(error.into()));
        assert!(Step4::poll(&mut active, ATTEMPT, ENDPOINT, 0, &mut provider).is_pending());
        for _ in 0..MAX_RECEIVES_PER_POLL - 1 {
            fixture.queue(challenge(), ENDPOINT);
        }
        fixture
            .io
            .borrow_mut()
            .incoming
            .push_back(Err(ErrorKind::Interrupted.into()));
        assert!(Step4::poll(&mut active, ATTEMPT, ENDPOINT, 0, &mut provider).is_pending());
        assert_eq!(fixture.io.borrow().sends.len(), 3);
        let Poll::Ready(Ok(issued)) = Step4::poll(&mut active, ATTEMPT, ENDPOINT, 0, &mut provider)
        else {
            panic!("expected first successful step 4");
        };
        assert_eq!(provider.calls, 1);
        assert!(!Issued::poll_replay(&mut Some(issued), ATTEMPT, ENDPOINT).unwrap());
        let io = fixture.io.borrow();
        assert_eq!(io.sends.len(), 4);
        assert_eq!(io.sends[2], io.sends[3]);
    }
}

#[test]
fn only_a_fresh_exact_duplicate_can_request_replay() {
    let mut fixture = Fixture::new();
    let mut issued = issue(&mut fixture);
    fixture.time.0.set(RETRY_MS);
    let mut altered = challenge();
    *altered.last_mut().unwrap() ^= 1;
    let mut oversized = challenge();
    oversized.resize(65_507, 0);
    fixture.queue(challenge(), WRONG_PORT);
    fixture.queue(altered, ENDPOINT);
    fixture.queue(oversized, ENDPOINT);
    fixture.queue(b"initivexpand2 l=AA==".to_vec(), ENDPOINT);
    for _ in 4..MAX_RECEIVES_PER_POLL {
        fixture.queue(cookie(), ENDPOINT);
    }
    fixture.queue(challenge(), ENDPOINT);
    assert!(!Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT).unwrap());
    assert_eq!(fixture.io.borrow().sends.len(), 3);

    fixture
        .io
        .borrow_mut()
        .send_outcomes
        .push_back(Err(ErrorKind::WouldBlock.into()));
    assert!(!Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT).unwrap());
    assert!(!Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT).unwrap());
    assert_eq!(fixture.io.borrow().sends.len(), 4);

    fixture.queue(challenge(), ENDPOINT);
    fixture.queue(challenge(), ENDPOINT);
    assert!(Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT).unwrap());
    let io = fixture.io.borrow();
    assert_eq!(io.incoming.len(), 1);
    assert_eq!(io.sends.len(), 5);
    assert_eq!(io.sends[2], io.sends[3]);
    assert_eq!(io.sends[2], io.sends[4]);
}

#[test]
fn step_four_and_replay_drop_the_socket_when_scope_changes() {
    let stale = Attempt {
        epoch: NonZeroU64::new(2).unwrap(),
        ..ATTEMPT
    };
    for (attempt, endpoint, expected) in [
        (stale, ENDPOINT, Failure::Stale),
        (ATTEMPT, WRONG_PORT, Failure::Endpoint),
    ] {
        let mut fixture = Fixture::new();
        let mut active = Some(Step4::new(fixture.handoff(challenge())));
        let mut provider = PublicInputs::default();
        assert!(matches!(
            Step4::poll(&mut active, attempt, endpoint, 1, &mut provider),
            Poll::Ready(Err(error)) if error == expected
        ));
        assert_eq!(provider.calls, 0);
        assert!(fixture.io.borrow().dropped);

        let mut fixture = Fixture::new();
        let mut issued = issue(&mut fixture);
        fixture.queue(challenge(), ENDPOINT);
        let old_receives = fixture.io.borrow().receives;
        assert_eq!(
            Issued::poll_replay(&mut issued, attempt, endpoint),
            Err(expected)
        );
        assert_eq!(
            Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT),
            Err(Failure::InvalidState)
        );
        let io = fixture.io.borrow();
        assert_eq!(io.receives, old_receives);
        assert_eq!(io.sends.len(), 3);
        assert!(io.dropped);
    }
}

#[test]
fn expiry_during_provider_or_receive_prevents_the_first_send() {
    for expire_in_provider in [false, true] {
        let mut fixture = Fixture::new();
        let mut active = Some(Step4::new(fixture.handoff(challenge())));
        let mut provider = PublicInputs::default();
        if expire_in_provider {
            provider.expire = Some(fixture.time.clone());
        } else {
            fixture.io.borrow_mut().advance_time_on_receive =
                Some((fixture.time.clone(), DEADLINE));
        }
        assert!(matches!(
            Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider),
            Poll::Ready(Err(Failure::Timeout))
        ));
        let io = fixture.io.borrow();
        assert!(io.dropped);
        assert_eq!(io.sends.len(), 2);
    }
}

#[test]
fn deadline_and_io_failures_retire_step_four_state() {
    for timeout in [false, true] {
        let mut fixture = Fixture::new();
        let mut active = Some(Step4::new(fixture.handoff(challenge())));
        let expected = if timeout {
            fixture.io.borrow_mut().advance_time_on_send = Some((fixture.time.clone(), DEADLINE));
            Failure::Timeout
        } else {
            fixture.io.borrow_mut().send_outcomes.push_back(Ok(1));
            Failure::Lost
        };
        assert!(matches!(
            Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut PublicInputs::default()),
            Poll::Ready(Err(error)) if error == expected
        ));
        assert!(fixture.io.borrow().dropped);
    }

    let mut fixture = Fixture::new();
    let mut issued = issue(&mut fixture);
    fixture.queue(challenge(), ENDPOINT);
    fixture.io.borrow_mut().advance_time_on_receive = Some((fixture.time.clone(), DEADLINE));
    assert_eq!(
        Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT),
        Err(Failure::Timeout)
    );
    let io = fixture.io.borrow();
    assert!(io.dropped);
    assert_eq!(io.sends.len(), 3);
}

#[test]
fn replay_expiring_while_matching_the_challenge_is_never_sent() {
    let mut fixture = Fixture::new();
    let mut issued = issue(&mut fixture);
    fixture.queue(challenge(), ENDPOINT);
    // Before receive, after receive and matching all precede the deadline.
    // The final permission to send must be sampled again after matching.
    fixture.time.0.set(DEADLINE - 3);
    fixture.time.1.set(1);
    assert_eq!(
        Issued::poll_replay(&mut issued, ATTEMPT, ENDPOINT),
        Err(Failure::Timeout)
    );
    let io = fixture.io.borrow();
    assert!(io.dropped);
    assert_eq!(io.sends.len(), 3);
}

#[test]
fn unsent_step_four_expires_at_the_original_deadline() {
    let mut fixture = Fixture::new();
    let mut active = Some(Step4::new(fixture.handoff(challenge())));
    let mut provider = PublicInputs::default();
    fixture.time.0.set(DEADLINE - 1);
    fixture
        .io
        .borrow_mut()
        .send_outcomes
        .push_back(Err(ErrorKind::WouldBlock.into()));
    assert!(Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider).is_pending());
    fixture.queue(challenge(), ENDPOINT);
    fixture.time.0.set(DEADLINE);
    assert!(matches!(
        Step4::poll(&mut active, ATTEMPT, ENDPOINT, 1, &mut provider),
        Poll::Ready(Err(Failure::Timeout))
    ));
    assert_eq!(provider.calls, 1);
    let io = fixture.io.borrow();
    assert!(io.dropped);
    assert_eq!(io.incoming.len(), 1);
    assert_eq!(io.sends.len(), 3);
}
