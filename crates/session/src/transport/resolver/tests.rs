use super::*;
use crate::control::{Command, Context, Error};
use crate::ports::Transport;
use crate::transport::{
    AuthenticatedPeer, Authentication, Backend, Driver, Event, FailureOrigin, Frame, Phase,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const HOST: &str = "voice.example.test";
const TARGET: &str = "node.example.test";
const LIMIT: u64 = 20;

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn context(epoch: u64) -> Context {
    Context::new(id(1), id(2), id(epoch))
}

fn addr(port: u16) -> SocketAddr {
    ([192, 0, 2, 7], port).into()
}

fn record(name: &str, priority: u16, weight: u16) -> Srv {
    Srv {
        target: name.into(),
        priority,
        weight,
        port: 9990,
    }
}

#[derive(Default)]
struct Lab {
    time: Cell<u64>,
    resolve_at: Cell<Option<u64>>,
    return_at: Cell<Option<u64>>,
    release_at: Cell<Option<u64>>,
    live: Cell<bool>,
    polls: Cell<usize>,
    queries: RefCell<Vec<Query>>,
    response: Cell<Option<(Query, Answer)>>,
    draw: Cell<u32>,
    draw_bound: Cell<u32>,
    fail_start: Cell<bool>,
    finish_at: Cell<Option<u64>>,
    exact: Cell<Option<SocketAddr>>,
    acquired: Cell<Option<SocketAddr>>,
}

impl Clock for Rc<Lab> {
    fn now_ms(&self) -> u64 {
        self.time.get()
    }
}

impl Lab {
    fn latest(&self) -> Query {
        self.queries.borrow().last().unwrap().clone()
    }

    fn reply(&self, answer: Answer) {
        self.response.set(Some((self.latest(), answer)));
    }
}

struct Handle(Rc<Lab>);
impl Drop for Handle {
    fn drop(&mut self) {
        assert!(self.0.live.replace(false));
        if let Some(now) = self.0.release_at.take() {
            self.0.time.set(now);
        }
    }
}

impl PlatformDns for Rc<Lab> {
    type Handle = Handle;

    fn start(&mut self, query: &Query) -> Result<Handle, DnsError> {
        if self.fail_start.get() {
            return Err(DnsError);
        }
        assert!(!self.live.replace(true));
        self.queries.borrow_mut().push(query.clone());
        if let Some(now) = self.finish_at.take() {
            self.time.set(now);
        }
        Ok(Handle(self.clone()))
    }

    fn poll(&mut self, handle: &mut Handle) -> Poll<(Query, Answer)> {
        assert!(Rc::ptr_eq(self, &handle.0) && self.live.get());
        self.polls.set(self.polls.get() + 1);
        if let Some(now) = self.finish_at.take() {
            self.time.set(now);
        }
        self.response.take().map_or(Poll::Pending, Poll::Ready)
    }

    fn draw(&mut self, upper_exclusive: u32) -> u32 {
        self.draw_bound.set(upper_exclusive);
        self.draw.get()
    }
}

type TestResolver = Resolver<Rc<Lab>, Rc<Lab>>;
struct Adapter(TestResolver, Rc<Lab>);

impl Backend for Adapter {
    type Resolution = Resolution<Handle>;
    type Connection = ();
    type Request = ();

    fn resolve(
        &mut self,
        attempt: Attempt,
        setup_deadline_ms: u64,
    ) -> Result<Self::Resolution, Failure> {
        if let Some(now) = self.1.resolve_at.take() {
            self.1.time.set(now);
        }
        let result = self.0.resolve(attempt, setup_deadline_ms);
        if let Some(now) = self.1.return_at.take() {
            self.1.time.set(now);
        }
        result
    }

    fn poll_resolution(
        &mut self,
        op: &mut Self::Resolution,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        let result = self.0.poll_resolution(op);
        if let Some(now) = self.1.return_at.take() {
            self.1.time.set(now);
        }
        result
    }

    fn acquire(&mut self, epoch: NonZeroU64, endpoint: SocketAddr) -> Result<(), Failure> {
        let exact = self.0.take_preview(epoch, endpoint)?;
        if self.1.exact.get().is_some_and(|allowed| allowed != exact) {
            return Err(Failure::Endpoint);
        }
        assert!(self.1.acquired.replace(Some(exact)).is_none());
        Ok(())
    }

    fn poll_peer(&mut self, _: &mut ()) -> Poll<Result<AuthenticatedPeer, Failure>> {
        unreachable!()
    }
    fn authenticate(&mut self, _: &mut (), _: &Authentication) -> Result<(), Failure> {
        unreachable!()
    }
    fn bind_context(&mut self, _: &mut (), _: Context) {
        unreachable!()
    }
    fn poll_frame(&mut self, _: &mut ()) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        unreachable!()
    }
    fn send(&mut self, _: &mut (), _: Command) -> Result<(), Error> {
        unreachable!()
    }
    fn quit(&mut self, _: &mut (), _: u64) -> Result<(), Failure> {
        unreachable!()
    }
    fn poll_quit(&mut self, _: &mut ()) -> Poll<Result<(), Failure>> {
        unreachable!()
    }
}

fn setup(input: &str) -> (TestResolver, Rc<Lab>) {
    let lab = Rc::new(Lab::default());
    let resolver = Resolver::new(id(1), input, lab.clone(), lab.clone(), LIMIT).unwrap();
    (resolver, lab)
}

fn start(input: &str) -> (Driver<Adapter, Rc<Lab>>, Rc<Lab>) {
    let lab = Rc::new(Lab::default());
    let address = input.parse::<ServerAddress>().unwrap();
    let driver = address
        .start_driver(context(1), lab.clone(), lab.clone(), LIMIT, |resolver| {
            Adapter(resolver, lab.clone())
        })
        .unwrap();
    (driver, lab)
}

#[test]
fn direct_entry_uses_the_selected_identity_only_at_the_owner_boundary() {
    let lab = Rc::new(Lab::default());
    let candidate = Context::new(id(21), id(22), id(23));
    let address = "voice.example.test:12000".parse::<ServerAddress>().unwrap();
    assert!(lab.queries.borrow().is_empty());
    let mut driver = address
        .start_driver(candidate, lab.clone(), lab.clone(), LIMIT, |resolver| {
            Adapter(resolver, lab.clone())
        })
        .unwrap();
    assert_eq!(
        lab.latest().attempt,
        Attempt {
            server: id(21),
            epoch: id(23)
        }
    );
    lab.reply(Answer::Absent);
    assert_eq!(driver.poll(), None);
    lab.reply(Answer::Addresses(vec![addr(0).ip()]));
    let endpoint = addr(12000);
    assert_eq!(driver.poll(), Some((candidate, Event::Resolved(endpoint))));
    let foreign = Context::new(candidate.server, id(99), candidate.epoch);
    assert_eq!(driver.approve(foreign, endpoint), Err(Failure::Stale));
    assert_eq!(lab.acquired.get(), None);
    driver.approve(candidate, endpoint).unwrap();
    assert_eq!(lab.acquired.get(), Some(endpoint));
}

#[test]
fn literals_skip_dns_and_only_exact_approval_acquires() {
    for (input, expected) in [
        ("192.0.2.7", addr(9987)),
        ("192.0.2.7:9988", addr(9988)),
        ("[2001:db8::7]", "[2001:db8::7]:9987".parse().unwrap()),
        (
            "[2001:db8::7]:65535",
            "[2001:db8::7]:65535".parse().unwrap(),
        ),
    ] {
        let (mut driver, lab) = start(input);
        assert_eq!(driver.poll(), Some((context(1), Event::Resolved(expected))));
        assert!(lab.queries.borrow().is_empty());
        assert_eq!(driver.approve(context(1), addr(1)), Err(Failure::Endpoint));
        assert_eq!(driver.approve(context(2), expected), Err(Failure::Stale));
        assert_eq!(lab.acquired.get(), None);
        driver.approve(context(1), expected).unwrap();
        assert_eq!(lab.acquired.get(), Some(expected));
    }
}

#[test]
fn only_absent_srv_uses_original_host_and_explicit_ports_override_both_paths() {
    for (input, srv, port) in [
        (HOST, false, 9987),
        (HOST, true, 9990),
        ("voice.example.test:9991", false, 9991),
        ("voice.example.test:9991", true, 9991),
    ] {
        let (mut driver, lab) = start(input);
        assert!(lab.latest().lookup == Lookup::Ts3UdpSrv("_ts3._udp.voice.example.test".into()));
        lab.reply(if srv {
            Answer::Srv(vec![record(TARGET, 0, 0)])
        } else {
            Answer::Absent
        });
        assert_eq!(driver.poll(), None);
        assert!(lab.latest().lookup == Lookup::Host(if srv { TARGET } else { HOST }.into()));
        lab.reply(Answer::Addresses(vec![
            addr(0).ip(),
            "::1".parse().unwrap(),
        ]));
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Resolved(addr(port))))
        );
        assert!(!lab.live.get());
        assert_eq!(lab.acquired.get(), None);
        driver.approve(context(1), addr(port)).unwrap();
        assert_eq!(lab.acquired.get(), Some(addr(port)));
        assert_eq!(lab.queries.borrow().len(), 2);
    }
}

#[test]
fn disconnect_and_drop_cancel_both_stages_without_another_poll() {
    for host in [false, true] {
        for disconnect in [false, true] {
            let (mut driver, lab) = start(HOST);
            if host {
                lab.reply(Answer::Absent);
                assert_eq!(driver.poll(), None);
            }
            assert_eq!(driver.poll(), None);
            assert!(lab.live.get());
            let polls = lab.polls.get();
            lab.reply(Answer::Absent);
            if disconnect {
                driver.disconnect(context(1));
                driver.disconnect(context(1));
                assert!(!lab.live.get());
                assert_eq!(driver.poll(), None);
                assert_eq!(driver.phase(), Phase::Closed);
            }
            drop(driver);
            assert!(!lab.live.get());
            assert_eq!(lab.polls.get(), polls);
            assert_eq!(lab.queries.borrow().len(), 1 + usize::from(host));
        }
    }
}

#[test]
fn stale_success_and_error_cannot_drive_a_fresh_epoch() {
    let (mut driver, lab) = start(HOST);
    let old = lab.latest();
    driver.disconnect(context(1));
    driver.start(context(2), None).unwrap();
    for answer in [Answer::Absent, Answer::Failed] {
        lab.response.set(Some((old.clone(), answer)));
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.queries.borrow().len(), 2);
    }
    lab.reply(Answer::Absent);
    assert_eq!(driver.poll(), None);
    lab.reply(Answer::Addresses(vec![addr(0).ip()]));
    assert_eq!(
        driver.poll(),
        Some((context(2), Event::Resolved(addr(9987))))
    );
}

fn delayed_driver() -> (Driver<Adapter, Rc<Lab>>, Rc<Lab>) {
    let lab = Rc::new(Lab::default());
    // The driver starts at zero, then the backend reaches the resolver 1 ms later.
    lab.resolve_at.set(Some(1));
    let resolver = Resolver::new(id(1), HOST, lab.clone(), lab.clone(), SETUP_TIMEOUT_MS).unwrap();
    let driver = Driver::new(Adapter(resolver, lab.clone()), lab.clone());
    (driver, lab)
}

#[test]
fn absent_srv_at_driver_deadline_never_starts_host_lookup() {
    let (mut driver, lab) = delayed_driver();
    driver.start(context(1), None).unwrap();
    lab.time.set(29_999);
    lab.reply(Answer::Absent);
    lab.finish_at.set(Some(30_000));
    let event = driver.poll();
    assert_eq!(lab.polls.get(), 1);
    assert_eq!(lab.queries.borrow().len(), 1);
    assert_eq!(event, Some((context(1), Event::Failed(Failure::Timeout))));
    assert!(!lab.live.get());
    assert_eq!(driver.phase(), Phase::Closed);
    assert_eq!(driver.poll(), None);
}

#[test]
fn address_at_driver_deadline_never_publishes_a_preview() {
    for during_release in [false, true] {
        let (mut driver, lab) = delayed_driver();
        driver.start(context(1), None).unwrap();
        lab.reply(Answer::Absent);
        assert_eq!(driver.poll(), None);
        lab.time.set(29_999);
        lab.reply(Answer::Addresses(vec![addr(0).ip()]));
        if during_release {
            lab.release_at.set(Some(30_000));
        } else {
            lab.finish_at.set(Some(30_000));
        }
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Timeout)))
        );
        assert_eq!(lab.polls.get(), 2);
        assert_eq!(lab.queries.borrow().len(), 2);
        assert!(!lab.live.get());
        assert_eq!(
            driver.backend.0.take_preview(id(1), addr(9987)),
            Err(Failure::Endpoint)
        );
        assert_eq!(driver.phase(), Phase::Closed);
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.acquired.get(), None);
    }
}

#[test]
fn driver_rechecks_resolution_start_and_poll_on_backend_return() {
    let (mut driver, lab) = delayed_driver();
    lab.resolve_at.set(Some(30_000));
    assert_eq!(driver.start(context(1), None), Err(Failure::Timeout));
    assert!(lab.queries.borrow().is_empty());

    let (mut driver, lab) = delayed_driver();
    lab.return_at.set(Some(30_000));
    assert_eq!(driver.start(context(1), None), Err(Failure::Timeout));
    assert_eq!(driver.phase(), Phase::Closed);
    assert!(!lab.live.get());

    for ready in [false, true] {
        let (mut driver, lab) = delayed_driver();
        driver.start(context(1), None).unwrap();
        lab.reply(Answer::Absent);
        assert_eq!(driver.poll(), None);
        lab.time.set(29_999);
        if ready {
            lab.reply(Answer::Addresses(vec![addr(0).ip()]));
        }
        lab.return_at.set(Some(30_000));
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Timeout)))
        );
        assert_eq!(driver.phase(), Phase::Closed);
        assert!(!lab.live.get());
        let failure = if ready {
            Failure::Timeout
        } else {
            Failure::Endpoint
        };
        assert_eq!(
            driver.backend.0.take_preview(id(1), addr(9987)),
            Err(failure)
        );
    }
}

#[test]
fn timely_preview_can_be_approved_until_the_absolute_setup_deadline() {
    let (mut driver, lab) = delayed_driver();
    lab.time.set(100);
    lab.resolve_at.set(Some(101));
    driver.start(context(1), None).unwrap();
    lab.time.set(30_099);
    lab.reply(Answer::Absent);
    assert_eq!(driver.poll(), None);
    lab.reply(Answer::Addresses(vec![addr(0).ip()]));
    assert_eq!(
        driver.poll(),
        Some((context(1), Event::Resolved(addr(9987))))
    );
    driver.approve(context(1), addr(9987)).unwrap();
    assert_eq!(lab.acquired.get(), Some(addr(9987)));

    // A shorter DNS timeout only bounds resolution, not approval.
    let (mut driver, lab) = start(HOST);
    lab.reply(Answer::Absent);
    assert_eq!(driver.poll(), None);
    lab.reply(Answer::Addresses(vec![addr(0).ip()]));
    assert_eq!(
        driver.poll(),
        Some((context(1), Event::Resolved(addr(9987))))
    );
    lab.time.set(LIMIT);
    driver.approve(context(1), addr(9987)).unwrap();
    assert_eq!(lab.acquired.get(), Some(addr(9987)));
}

#[test]
fn fixed_deadline_wins_over_queued_answers_in_either_stage() {
    for host in [false, true] {
        let (mut driver, lab) = start(HOST);
        if host {
            lab.time.set(LIMIT - 1);
            lab.reply(Answer::Absent);
            assert_eq!(driver.poll(), None);
            lab.reply(Answer::Addresses(vec![addr(0).ip()]));
        } else {
            lab.reply(Answer::Absent);
        }
        lab.time.set(LIMIT);
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Timeout)))
        );
        assert_eq!(lab.polls.get(), usize::from(host));
        assert!(!lab.live.get());
        assert_eq!(driver.poll(), None);
    }
}

#[test]
fn malformed_or_unauthorized_input_never_starts_dns() {
    let lab = Rc::new(Lab::default());
    for input in [
        "",
        ".",
        ":1",
        " voice",
        "voice ",
        "voice\n",
        "v\0",
        "-bad",
        "bad-",
        "bad..test",
        "voice..",
        "voice:",
        "voice:0",
        "voice:+80",
        "voice:65536",
        "voice:1:2",
        "ts3server://voice",
        "name@voice",
        "name:word@voice",
        "voice?key=x",
        "voice/path",
        "_ts3._udp.voice.test",
        "_tsdns._tcp.voice.test",
        "voice#fragment",
        "voice%40test",
        "[voice]",
        "[]",
        "[192.0.2.1]",
        "[::1",
        "[::1]x",
        "[::1]:",
        "[fe80::1%3]",
        "2001:db8::1",
        "127.1",
        "1.2.3.999",
        "192.0.2.01",
        "0x7f000001",
        "0x7f.0.0.1",
        "0.0.0.0",
        "[::]",
        "[::ffff:0.0.0.0]",
        "224.0.0.1",
        "[ff02::1]",
        "255.255.255.255",
        &"a".repeat(64),
        &"a".repeat(300),
        &vec!["x".repeat(61); 4].join("."),
    ] {
        assert!(matches!(
            Resolver::new(id(1), input, lab.clone(), lab.clone(), LIMIT),
            Err(Failure::Endpoint)
        ));
    }
    assert!(lab.queries.borrow().is_empty());
}

#[test]
fn srv_selects_within_lowest_priority_then_tries_remaining_targets_on_absence() {
    for draw in 0..=7 {
        let (mut driver, lab) = start(HOST);
        lab.draw.set(draw);
        lab.reply(Answer::Srv(vec![
            record("backup.test", 2, u16::MAX),
            record("one.test.", 1, 2),
            record("two.test", 1, 5),
            record("zero.test", 1, 0),
        ]));
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.draw_bound.get(), 8);
        let [selected, second, third] = match draw {
            0 => ["zero.test", "one.test", "two.test"],
            1..=2 => ["one.test", "zero.test", "two.test"],
            _ => ["two.test", "zero.test", "one.test"],
        };
        assert!(
            lab.latest().lookup == Lookup::Host(selected.into()),
            "draw {draw}"
        );
        lab.draw.set(0);
        for target in [second, third, "backup.test"] {
            lab.reply(Answer::Absent);
            assert_eq!(driver.poll(), None);
            assert!(lab.latest().lookup == Lookup::Host(target.into()));
        }
        lab.reply(Answer::Absent);
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Resolution)))
        );
        assert_eq!(lab.queries.borrow().len(), 5);
        assert!(!lab.live.get());
    }
}

#[test]
fn zero_weights_use_uniform_draw_and_weight_sum_does_not_wrap() {
    for (weight, draw, bound) in [(0, 1, 2), (u16::MAX, 131_070, 131_071)] {
        let (mut driver, lab) = start("voice.example.test.");
        lab.draw.set(draw);
        lab.reply(Answer::Srv(vec![
            record("first.test", 1, weight),
            record(TARGET, 1, weight),
        ]));
        assert_eq!(driver.poll(), None);
        assert_eq!(lab.draw_bound.get(), bound);
        assert!(lab.latest().lookup == Lookup::Host(TARGET.into()));
    }
}

#[test]
fn no_service_failures_and_invalid_srv_sets_never_query_another_name() {
    for answer in [
        Answer::Failed,
        Answer::Addresses(vec![addr(0).ip()]),
        Answer::Srv(vec![]),
        Answer::Srv(vec![record(".", 0, 0)]),
        Answer::Srv(vec![Srv {
            port: 0,
            ..record(TARGET, 0, 1)
        }]),
        Answer::Srv((0..=MAX_ANSWERS).map(|_| record(TARGET, 1, 1)).collect()),
    ]
    .into_iter()
    .chain(
        [
            ".",
            "",
            "name@test",
            "1.2.3.4",
            "host:123",
            "_tcp.test",
            "bad..test",
            "bad\0",
        ]
        .map(|target| Answer::Srv(vec![record(target, 9, 1), record(TARGET, 0, 1)])),
    ) {
        let (mut driver, lab) = start("voice.example.test:9991");
        lab.reply(answer);
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Resolution)))
        );
        assert!(!lab.live.get());
        assert_eq!(lab.queries.borrow().len(), 1);
        assert_eq!(lab.acquired.get(), None);
    }
}

#[test]
fn reject_entire_bad_address_set_and_never_fallback_on_host_error() {
    for answer in [
        Answer::Failed,
        Answer::Srv(vec![record(HOST, 0, 0)]),
        Answer::Addresses(vec![]),
        Answer::Addresses(vec![addr(0).ip(); MAX_ANSWERS + 1]),
    ]
    .into_iter()
    .chain(
        [
            "0.0.0.0",
            "::",
            "::ffff:224.0.0.1",
            "255.255.255.255",
            "ff02::1",
        ]
        .map(|ip| Answer::Addresses(vec![addr(0).ip(), ip.parse().unwrap()])),
    ) {
        let (mut driver, lab) = start(HOST);
        lab.reply(Answer::Srv(vec![
            record(TARGET, 1, 0),
            record("backup.test", 2, 0),
        ]));
        assert_eq!(driver.poll(), None);
        lab.reply(answer);
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Resolution)))
        );
        assert!(!lab.live.get());
        assert_eq!(lab.queries.borrow().len(), 2);
        assert_eq!(lab.acquired.get(), None);
    }
}

#[test]
fn wrong_kind_or_name_cannot_trigger_a_followup() {
    for lookup in [
        Lookup::Host(HOST.into()),
        Lookup::Ts3UdpSrv("_other._tcp.example.test".into()),
    ] {
        let (mut driver, lab) = start(HOST);
        lab.response.set(Some((
            Query {
                lookup,
                ..lab.latest()
            },
            Answer::Absent,
        )));
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Resolution)))
        );
        assert_eq!(lab.queries.borrow().len(), 1);
        assert!(!lab.live.get());
    }
}

#[test]
fn resolver_binds_server_epoch_and_handle_and_consumes_exact_preview_once() {
    let (mut resolver, lab) = setup(HOST);
    let (mut other, _) = setup(HOST);
    let attempt = Attempt::from(context(2));
    assert!(matches!(
        resolver.resolve(
            Attempt {
                server: id(4),
                ..attempt
            },
            SETUP_TIMEOUT_MS,
        ),
        Err(Failure::Stale)
    ));
    let mut op = resolver.resolve(attempt, SETUP_TIMEOUT_MS).unwrap();
    let _other = other.resolve(attempt, SETUP_TIMEOUT_MS).unwrap();
    assert_eq!(
        other.poll_resolution(&mut op),
        Poll::Ready(Err(Failure::Stale))
    );
    assert!(matches!(
        resolver.resolve(context(3).into(), SETUP_TIMEOUT_MS),
        Err(Failure::InvalidState)
    ));
    drop(op);
    assert!(!lab.live.get());
    assert!(matches!(
        resolver.resolve(attempt, SETUP_TIMEOUT_MS),
        Err(Failure::Stale)
    ));
    assert!(matches!(
        resolver.resolve(context(1).into(), SETUP_TIMEOUT_MS),
        Err(Failure::Stale)
    ));
    assert_eq!(lab.queries.borrow().len(), 1);
    assert_eq!(lab.polls.get(), 0);
    let mut next = resolver
        .resolve(context(3).into(), SETUP_TIMEOUT_MS)
        .unwrap();
    lab.reply(Answer::Absent);
    assert_eq!(resolver.poll_resolution(&mut next), Poll::Pending);
    lab.reply(Answer::Addresses(vec![addr(0).ip()]));
    assert_eq!(
        resolver.poll_resolution(&mut next),
        Poll::Ready(Ok((context(3).into(), addr(9987))))
    );
    assert!(!lab.live.get());
    assert_eq!(
        resolver.take_preview(id(2), addr(9987)),
        Err(Failure::Stale)
    );
    assert_eq!(
        resolver.take_preview(id(3), addr(9988)),
        Err(Failure::Endpoint)
    );
    assert_eq!(resolver.take_preview(id(3), addr(9987)), Ok(addr(9987)));
    assert_eq!(
        resolver.take_preview(id(3), addr(9987)),
        Err(Failure::Endpoint)
    );
}

#[test]
fn clientek_consumes_only_the_exact_preview_and_keeps_its_setup_cutoff() {
    let (mut resolver, lab) = setup("192.0.2.7:9987");
    let attempt = context(3).into();
    let mut lookup = resolver.resolve(attempt, 15).unwrap();
    assert_eq!(
        resolver.poll_resolution(&mut lookup),
        Poll::Ready(Ok((attempt, addr(9987))))
    );
    let revision = std::num::NonZeroU32::new(81).unwrap();
    let mut begin = |epoch, peer| resolver.begin_clientek(epoch, peer, revision, 1, [7; 4]);
    assert_eq!(begin(id(2), addr(9987)).err(), Some(Failure::Stale));
    assert_eq!(begin(id(3), addr(9988)).err(), Some(Failure::Endpoint));
    lab.time.set(14);
    let opening = begin(id(3), addr(9987));
    assert_eq!(begin(id(3), addr(9987)).err(), Some(Failure::Endpoint));
    if !cfg!(windows) {
        assert_eq!(opening.err(), Some(Failure::InvalidState));
        return;
    }
    let mut opening = opening.unwrap();
    let (peer, hello) = opening.outbound().unwrap().unwrap();
    assert_eq!(peer, addr(9987));
    assert_eq!(&hello[13..17], &revision.get().to_be_bytes());
    lab.time.set(15);
    assert_eq!(opening.outbound().err(), Some(Failure::Timeout));
}

#[test]
fn inconsistent_driver_override_cannot_retarget_the_configured_endpoint() {
    let (resolver, lab) = setup("192.0.2.7:9991");
    let mut driver = Driver::new(Adapter(resolver, lab.clone()), lab.clone());
    driver.start(context(1), NonZeroU16::new(9992)).unwrap();
    assert_eq!(
        driver.poll(),
        Some((context(1), Event::Resolved(addr(9992))))
    );
    assert_eq!(
        driver.approve(context(1), addr(9992)),
        Err(Failure::Endpoint)
    );
    assert_eq!(lab.acquired.get(), None);
}

#[test]
fn zero_or_exhausted_time_never_opens_a_query_or_wraps() {
    for (now, limit) in [(1, 0), (u64::MAX, 1)] {
        let lab = Rc::new(Lab::default());
        lab.time.set(now);
        let mut resolver = Resolver::new(id(1), HOST, lab.clone(), lab.clone(), limit).unwrap();
        assert!(matches!(
            resolver.resolve(context(1).into(), u64::MAX),
            Err(Failure::Timeout)
        ));
        assert!(lab.queries.borrow().is_empty());
    }
    let (mut resolver, lab) = setup(HOST);
    lab.time.set(u64::MAX - 1);
    let mut op = resolver.resolve(context(1).into(), u64::MAX).unwrap();
    lab.time.set(u64::MAX);
    assert_eq!(
        resolver.poll_resolution(&mut op),
        Poll::Ready(Err(Failure::Timeout))
    );
    assert!(!lab.live.get());
    assert_eq!(lab.polls.get(), 0);
}

#[test]
fn backend_rechecks_configured_endpoint_even_after_driver_approval() {
    for changed in [addr(9988), ([192, 0, 2, 8], 9987).into()] {
        let (mut driver, lab) = start(HOST);
        lab.reply(Answer::Absent);
        assert_eq!(driver.poll(), None);
        lab.reply(Answer::Addresses(vec![addr(0).ip(), changed.ip()]));
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Resolved(addr(9987))))
        );
        lab.exact.set(Some(changed));
        assert_eq!(
            driver.approve(context(1), addr(9987)),
            Err(Failure::Endpoint)
        );
        assert_eq!(lab.acquired.get(), None);
        assert_eq!(lab.queries.borrow().len(), 2);
    }
}

#[test]
fn deadline_crossed_inside_platform_call_releases_immediately() {
    let (mut resolver, lab) = setup(HOST);
    lab.finish_at.set(Some(LIMIT));
    assert!(matches!(
        resolver.resolve(context(1).into(), SETUP_TIMEOUT_MS),
        Err(Failure::Timeout)
    ));
    assert!(!lab.live.get());
    let (mut driver, lab) = start(HOST);
    lab.reply(Answer::Absent);
    lab.finish_at.set(Some(LIMIT));
    assert_eq!(
        driver.poll(),
        Some((context(1), Event::Failed(Failure::Timeout)))
    );
    assert!(!lab.live.get());
    assert_eq!(lab.queries.borrow().len(), 1);
}

#[test]
fn failed_start_and_invalid_draw_are_terminal() {
    let (mut resolver, lab) = setup(HOST);
    lab.fail_start.set(true);
    assert!(matches!(
        resolver.resolve(context(1).into(), SETUP_TIMEOUT_MS),
        Err(Failure::Resolution)
    ));
    assert!(!lab.live.get());
    for fail_start in [false, true] {
        let (mut driver, lab) = start(HOST);
        lab.fail_start.set(fail_start);
        lab.draw.set(if fail_start { 0 } else { 3 });
        lab.reply(Answer::Srv(vec![
            record(TARGET, 1, 1),
            record("backup.test", 1, 1),
        ]));
        assert_eq!(
            driver.poll(),
            Some((context(1), Event::Failed(Failure::Resolution)))
        );
        assert!(!lab.live.get());
        assert_eq!(lab.queries.borrow().len(), 1);
    }
}

#[test]
fn absent_host_is_not_queried_again_for_another_port() {
    let (mut driver, lab) = start(HOST);
    lab.reply(Answer::Srv(vec![
        record(TARGET, 0, 1),
        Srv {
            port: 9991,
            ..record("NODE.example.test.", 1, 1)
        },
        record("backup.test", 2, 1),
    ]));
    assert_eq!(driver.poll(), None);
    lab.reply(Answer::Absent);
    assert_eq!(driver.poll(), None);
    assert!(lab.latest().lookup == Lookup::Host("backup.test".into()));
    lab.reply(Answer::Addresses(vec![addr(0).ip()]));
    assert_eq!(
        driver.poll(),
        Some((context(1), Event::Resolved(addr(9990))))
    );
}
