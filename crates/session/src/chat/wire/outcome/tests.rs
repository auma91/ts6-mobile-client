use super::*;
use crate::chat::{Chat, Membership, Scope};
use crate::control::{Capability, Control, Evidence, Outcome, Target, ACK_TIMEOUT_MS};
use crate::ports::mock::{MockAudio, MockKey};
use crate::ports::Clock;
use crate::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
    PeerFingerprint,
};
use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::task::Poll;

const ROOM: ChannelId = id(21);
const ENDPOINT: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(
    std::net::Ipv4Addr::new(192, 0, 2, 7),
    9987,
));
const OK: &[u8] = b"error id=0 msg=ok return_code=2";

const fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

#[derive(Default)]
struct Lab {
    payloads: Payloads,
    origin: Cell<Option<(SetupToken, Context)>>,
    input: Cell<Option<Input>>,
    writes: RefCell<Vec<Vec<u8>>>,
    quits: RefCell<Vec<Vec<u8>>>,
    quit_received_at: Cell<Option<u64>>,
    fail_write: Cell<bool>,
    last_code: u32,
    now: Cell<u64>,
}

enum Input {
    Outcome(AuthenticatedOutcome<'static>),
    Lost,
}

struct Link {
    drain: Option<QuitDrain>,
    epoch: NonZeroU64,
    setup: Option<(Context, CommandOutcomes)>,
    sequence: u64,
}

impl Clock for &Lab {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
}

impl Backend for &Lab {
    type Resolution = Attempt;
    type Connection = Link;
    type Request = ChannelTextRequest;

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(
        &mut self,
        attempt: &mut Attempt,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*attempt, ENDPOINT)))
    }

    fn acquire(&mut self, epoch: NonZeroU64, address: SocketAddr) -> Result<Link, Failure> {
        assert_eq!(address, ENDPOINT);
        Ok(Link {
            drain: None,
            epoch,
            setup: None,
            sequence: 0,
        })
    }

    fn poll_peer(&mut self, link: &mut Link) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: link.epoch,
            server: id(1),
            endpoint: ENDPOINT,
            fingerprint: PeerFingerprint::new([5; 32]),
        }))
    }

    fn authenticate(&mut self, link: &mut Link, auth: &Authentication) -> Result<(), Failure> {
        let mut outcomes = CommandOutcomes::new(auth.token());
        outcomes.last_code = self.last_code;
        // Reserve a code for an unrelated command on the same connection.
        assert_eq!(outcomes.reserve_code().unwrap().get(), self.last_code + 1);
        link.setup = Some((auth.context(), outcomes));
        Ok(())
    }

    fn bind_context(&mut self, link: &mut Link, context: Context) {
        let (bound, outcomes) = link.setup.as_mut().unwrap();
        outcomes.bind_context(context).unwrap();
        *bound = context;
        self.origin.set(Some((outcomes.setup, context)));
    }

    fn poll_frame(&mut self, link: &mut Link) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        let (context, outcomes) = link.setup.as_mut().unwrap();
        let incoming = match link.sequence {
            0 => Incoming::Admitted,
            1 => Incoming::Synchronized(ROOM),
            _ => match self.input.take() {
                Some(Input::Outcome(outcome)) => {
                    link.sequence = outcome.sequence.get();
                    return outcomes
                        .receive(outcome)
                        .ok()
                        .flatten()
                        .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)));
                }
                Some(Input::Lost) => Incoming::Update(Update::Lost),
                None => return Poll::Pending,
            },
        };
        link.sequence += 1;
        Poll::Ready(Ok(Frame {
            context: *context,
            sequence: link.sequence,
            incoming,
        }))
    }

    fn send(
        &mut self,
        link: &mut Link,
        command: Command,
    ) -> Result<ChannelTextRequest, control::Error> {
        link.setup.as_mut().unwrap().1.write_channel_text(
            &self.payloads,
            command,
            Some(ROOM),
            |encoded| {
                self.writes.borrow_mut().push(encoded.to_vec());
                if self.fail_write.get() {
                    return Err(control::Error::Busy);
                }
                Ok(())
            },
        )
    }

    fn quit(&mut self, link: &mut Link, deadline: u64) -> Result<(), Failure> {
        let (context, mut outcomes) = link.setup.take().ok_or(Failure::InvalidState)?;
        // Closing before publication can bind the setup registration for the final command.
        outcomes.bind_context(context).map_err(|_| Failure::Stale)?;
        let setup = outcomes.setup;
        link.drain =
            Some(
                outcomes.begin_quit(setup, context, link.sequence, self, deadline, |bytes| {
                    self.quits.borrow_mut().push(bytes.to_vec());
                    Ok(())
                })?,
            );
        Ok(())
    }

    fn poll_quit(&mut self, link: &mut Link) -> Poll<Result<(), Failure>> {
        let frame = match self.input.take() {
            Some(Input::Lost) => return Poll::Ready(Err(Failure::Lost)),
            Some(Input::Outcome(reply)) => Some(reply),
            None => None,
        };
        if let Some(now) = self.quit_received_at.take() {
            self.now.set(now);
        }
        link.drain.as_mut().unwrap().poll(self, frame)
    }
}

type TestDriver<'a> = Driver<&'a Lab, &'a Lab>;

fn keys() -> MockKey {
    MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    }
}

fn synchronize(driver: &mut TestDriver<'_>, epoch: u64) -> Context {
    let context = Context::new(id(1), id(2), id(epoch));
    driver.start(context, None).unwrap();
    assert_eq!(driver.poll(), Some((context, Event::Resolved(ENDPOINT))));
    driver.approve(context, ENDPOINT).unwrap();
    assert_eq!(driver.poll(), Some((context, Event::Verified)));
    driver.take_verified_peer(context).unwrap();
    driver.authenticate(context, &keys()).unwrap();
    assert_eq!(driver.poll(), Some((context, Event::Admitted)));
    assert_eq!(driver.poll(), Some((context, Event::Ready(ROOM))));
    context
}

struct Client<'driver, 'lab> {
    driver: &'driver RefCell<TestDriver<'lab>>,
    control: Control<&'driver RefCell<TestDriver<'lab>>, MockAudio, &'lab Lab>,
    chat: Chat,
    scope: Scope,
    lab: &'lab Lab,
}

impl<'driver, 'lab> Client<'driver, 'lab> {
    fn new(driver: &'driver RefCell<TestDriver<'lab>>, lab: &'lab Lab) -> Self {
        let candidate = synchronize(&mut driver.borrow_mut(), 1);
        let control = Driver::ready(driver, candidate, &keys(), MockAudio::default(), lab).unwrap();
        let mut chat = Chat::new(&control, lab.payloads.clone());
        let scope = chat.sync(&control).unwrap();
        let mut client = Self {
            driver,
            control,
            chat,
            scope,
            lab,
        };
        client.add_membership();
        client
    }

    fn add_membership(&mut self) {
        self.chat
            .replace_membership(
                &self.control,
                self.scope,
                id(1),
                Membership {
                    local: id(9),
                    peers: &[],
                    send_server: Capability::Unknown,
                    send_channel: Capability::Available(Evidence::Synthetic),
                },
            )
            .unwrap();
    }

    fn draft(&mut self, text: &str) -> NonZeroU64 {
        self.chat
            .draft(&self.control, self.scope, Target::Channel(ROOM), text)
            .unwrap()
    }

    fn send(&mut self, request: u64) {
        let draft = self.draft("test message");
        self.chat
            .send(&mut self.control, draft, id(request))
            .unwrap();
    }

    fn receive(&mut self, sequence: u64, bytes: &'static [u8]) -> Option<Update> {
        self.receive_from(self.lab.origin.get().unwrap(), sequence, bytes)
    }

    fn receive_from(
        &mut self,
        (setup, context): (SetupToken, Context),
        sequence: u64,
        bytes: &'static [u8],
    ) -> Option<Update> {
        self.lab
            .input
            .set(Some(Input::Outcome(AuthenticatedOutcome {
                setup,
                context,
                sequence: id(sequence),
                bytes,
            })));
        self.poll_update()
    }

    fn poll_update(&mut self) -> Option<Update> {
        let (context, event) = self.driver.borrow_mut().poll()?;
        let Event::Update(sequence, update) = event else {
            panic!("expected a control update");
        };
        self.control.update(context, sequence, update).unwrap();
        self.chat.sync(&self.control).unwrap();
        Some(update)
    }

    fn latest_outcome(&self) -> Outcome {
        self.chat.attempts().last().unwrap().outcome()
    }
}

#[test]
fn close_sends_one_quit_and_only_its_matching_outcome_finishes_the_drain() {
    use crate::transport::Phase;
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    client.send(1);
    let (setup, context) = lab.origin.get().unwrap();
    client.control.close();
    client.control.close();
    assert_eq!(driver.borrow().phase(), Phase::Closing);
    assert_eq!(
        &lab.quits.borrow()[0],
        b"clientdisconnect reasonid=8 reasonmsg=Shutdown return_code=3"
    );
    let done = b"error id=0 msg=ok return_code=3";
    let other = Context::new(context.server, context.identity, context.epoch);
    for (scope, seq, bytes) in [
        (context, 2, done.as_slice()),
        (other, 3, done),
        (context, 4, OK),
        (context, 4, done),
    ] {
        lab.input.set(Some(Input::Outcome(AuthenticatedOutcome {
            setup,
            context: scope,
            sequence: id(seq),
            bytes,
        })));
        assert_eq!(driver.borrow_mut().poll(), None);
        assert_eq!(driver.borrow().phase(), Phase::Closing);
    }
    lab.input.set(Some(Input::Outcome(AuthenticatedOutcome {
        setup,
        context,
        sequence: id(5),
        bytes: done,
    })));
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(driver.borrow().phase(), Phase::Closed);
    assert_eq!(lab.quits.borrow().len(), 1);
}

#[test]
fn quit_never_reuses_a_code_or_extends_the_original_deadline() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let _client = Client::new(&driver, &lab);
    let (setup, context) = lab.origin.get().unwrap();
    let make = || {
        let mut tracker = CommandOutcomes::new(setup);
        tracker.bind_context(context).unwrap();
        tracker
    };
    let clock = &lab;
    let stale = Context::new(context.server, context.identity, context.epoch);
    assert!(matches!(
        make().begin_quit(setup, stale, 1, &clock, 10, |_| unreachable!()),
        Err(Failure::Stale)
    ));
    let mut exhausted = make();
    exhausted.last_code = u32::MAX;
    assert!(matches!(
        exhausted.begin_quit(setup, context, 1, &clock, 10, |_| unreachable!()),
        Err(Failure::InvalidState)
    ));
    assert!(matches!(
        make().begin_quit(setup, context, 1, &clock, 10, |_| Err(Failure::Lost)),
        Err(Failure::Lost)
    ));
    let mut drain = make()
        .begin_quit(setup, context, 1, &clock, 10, |_| Ok(()))
        .unwrap();
    assert!(matches!(
        make().begin_quit(setup, context, 1, &clock, 10, |_| {
            lab.now.set(10);
            Ok(())
        }),
        Err(Failure::Timeout)
    ));
    assert!(matches!(
        make().begin_quit(setup, context, 1, &clock, 10, |_| unreachable!()),
        Err(Failure::Timeout)
    ));
    let late = AuthenticatedOutcome {
        setup,
        context,
        sequence: id(2),
        bytes: b"error id=0 msg=ok return_code=1",
    };
    assert_eq!(
        drain.poll(&clock, Some(late)),
        Poll::Ready(Err(Failure::Timeout))
    );
    assert_eq!(
        drain.poll(&clock, None),
        Poll::Ready(Err(Failure::InvalidState))
    );
}

#[test]
fn quit_rejection_seen_during_last_poll_stops_reconnect() {
    use crate::transport::QUIT_TIMEOUT_MS;
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    let (setup, context) = lab.origin.get().unwrap();
    client.control.close();
    lab.now.set(QUIT_TIMEOUT_MS - 1);
    lab.quit_received_at.set(Some(QUIT_TIMEOUT_MS));
    lab.input.set(Some(Input::Outcome(AuthenticatedOutcome {
        setup,
        context,
        sequence: id(3),
        bytes: b"error id=256 msg=denied return_code=2",
    })));
    assert!(matches!(
        driver.borrow_mut().poll(),
        Some((_, Event::Failed(Failure::Protocol)))
    ));
    let newer = Context::new(context.server, context.identity, id(2));
    assert!(driver.borrow_mut().start(newer, None).is_err());
}

#[test]
fn quit_denial_is_terminal_only_for_the_original_setup() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    let (setup, context) = lab.origin.get().unwrap();
    let other_lab = Lab::default();
    let other_driver = RefCell::new(Driver::new(&other_lab, &other_lab));
    let _other_client = Client::new(&other_driver, &other_lab);
    let (unrelated, _) = other_lab.origin.get().unwrap();
    client.control.close();
    let denial = b"error id=256 msg=denied return_code=2";
    for (token, sequence, bytes) in [
        (unrelated, 99, denial.as_slice()),
        (setup, 3, b"error id=0 msg=ok return_code=2 return_code=2"),
    ] {
        lab.input.set(Some(Input::Outcome(AuthenticatedOutcome {
            setup: token,
            context,
            sequence: id(sequence),
            bytes,
        })));
        assert_eq!(driver.borrow_mut().poll(), None);
        assert_eq!(driver.borrow().phase(), crate::transport::Phase::Closing);
    }
    lab.input.set(Some(Input::Outcome(AuthenticatedOutcome {
        setup,
        context,
        sequence: id(4),
        bytes: denial,
    })));
    assert!(matches!(
        driver.borrow_mut().poll(),
        Some((_, Event::Failed(Failure::Protocol)))
    ));
    assert_eq!(driver.borrow().phase(), crate::transport::Phase::Closed);
    assert_eq!(lab.quits.borrow().len(), 1);
}

#[test]
fn exact_server_results_resolve_the_original_sends_without_an_echo() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    let draft = client.draft("text return_code=1 | fixture");
    let receipt = client.chat.send(&mut client.control, draft, id(1)).unwrap();
    assert_eq!(client.latest_outcome(), Outcome::Pending);
    assert_eq!(
        &lab.writes.borrow()[0],
        br"sendtextmessage targetmode=2 msg=text\sreturn_code=1\s\p\sfixture return_code=2"
    );
    for (sequence, bytes) in [
        (3, &b"error id=0 msg=ok return_code=1"[..]),
        (4, b"error id=0 msg=ok"),
        (5, br"error id=0 msg=ok\sreturn_code=2"),
        (6, b"error id=0 msg=ok return_code=2 return_code=2"),
        (7, b"error id=0 msg=ok return_code=2 return_code=3"),
        (
            8,
            b"error id=0 msg=ok return_code=2|id=512 msg=denied return_code=2",
        ),
        (9, b"error id=0 msg=ok return_code=02"),
    ] {
        assert_eq!(client.receive(sequence, bytes), None);
        assert_eq!(client.latest_outcome(), Outcome::Pending);
    }
    assert_eq!(client.receive(10, OK), Some(Update::Ack(id(1), true)));
    let attempt = client.chat.attempts().next().unwrap();
    assert_eq!(attempt.identity(), receipt);
    assert_eq!(attempt.outcome(), Outcome::Accepted);
    assert_eq!(attempt.echo_sequence(), None);
    assert_eq!(client.chat.history().count(), 0);

    client.send(2);
    assert_eq!(
        client.receive(11, b"error id=512 msg=late return_code=2"),
        None
    );
    assert_eq!(client.latest_outcome(), Outcome::Pending);
    let denial = br"error return_code=3 msg=insufficient\sclient\spermissions id=2568";
    assert_eq!(client.receive(12, denial), Some(Update::Ack(id(2), false)));
    assert_eq!(client.latest_outcome(), Outcome::Denied);
    assert_eq!(client.receive(13, denial), None);
    assert_eq!(client.chat.history().count(), 0);
}

#[test]
fn a_taken_write_error_and_timeout_retire_correlation_before_slot_reuse() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    lab.fail_write.set(true);
    let unsupported = client.draft("unsupported\u{1f}");
    assert_eq!(
        client.chat.send(&mut client.control, unsupported, id(1)),
        Err(control::Error::Unsupported.into())
    );
    assert!(client.chat.draft_text(unsupported).is_some());
    assert!(lab.writes.borrow().is_empty());
    assert_eq!(client.chat.attempts().count(), 0);

    let valid = client.draft("uncertain");
    assert_eq!(
        client.chat.send(&mut client.control, valid, id(1)),
        Err(crate::chat::Error::HandoffUncertain)
    );
    assert!(client.chat.draft_text(valid).is_none());
    assert_eq!(client.latest_outcome(), Outcome::Uncertain);

    lab.fail_write.set(false);
    client.send(2);
    assert_eq!(client.receive(3, OK), None);
    assert_eq!(client.latest_outcome(), Outcome::Pending);
    lab.now.set(ACK_TIMEOUT_MS);
    client.control.tick();
    client.chat.sync(&client.control).unwrap();
    assert_eq!(client.latest_outcome(), Outcome::Uncertain);

    client.send(3);
    assert_eq!(client.receive(4, b"error id=0 msg=ok return_code=3"), None);
    assert_eq!(client.latest_outcome(), Outcome::Pending);
    assert_eq!(
        client.receive(5, b"error id=0 msg=ok return_code=4"),
        Some(Update::Ack(id(3), true))
    );
    assert_eq!(client.latest_outcome(), Outcome::Accepted);
    assert_eq!(lab.writes.borrow().len(), 3);
}

#[test]
fn reconnect_can_reuse_wire_and_request_numbers_under_a_new_setup_only() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    client.send(1);
    let old = lab.origin.get().unwrap();
    lab.input.set(Some(Input::Lost));
    assert_eq!(client.poll_update(), Some(Update::Lost));
    assert_eq!(client.latest_outcome(), Outcome::Uncertain);

    let candidate = synchronize(&mut driver.borrow_mut(), 2);
    client.scope = client
        .chat
        .reconnect_driver(&mut client.control, &driver, candidate, &keys())
        .unwrap();
    client.add_membership();
    client.send(1);
    let new = lab.origin.get().unwrap();
    assert_ne!(old.0, new.0);
    assert_eq!(lab.writes.borrow()[0], lab.writes.borrow()[1]);
    for (sequence, origin) in [(3, old), (4, (old.0, new.1)), (5, (new.0, old.1))] {
        assert_eq!(client.receive_from(origin, sequence, OK), None);
        assert_eq!(client.latest_outcome(), Outcome::Pending);
    }
    assert_eq!(client.receive(6, OK), Some(Update::Ack(id(1), true)));
    let mut attempts = client.chat.attempts();
    assert_eq!(attempts.next().unwrap().outcome(), Outcome::Uncertain);
    assert_eq!(attempts.next().unwrap().outcome(), Outcome::Accepted);
}

#[test]
fn code_exhaustion_rejects_before_the_next_draft_is_taken() {
    let lab = Lab {
        last_code: u32::MAX - 2,
        ..Lab::default()
    };
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&driver, &lab);
    client.send(1);
    assert!(lab.writes.borrow()[0].ends_with(b" return_code=4294967295"));
    assert_eq!(
        client.receive(3, b"error id=0 msg=ok return_code=4294967295"),
        Some(Update::Ack(id(1), true))
    );
    let draft = client.draft("still staged");
    assert_eq!(
        client.chat.send(&mut client.control, draft, id(2)),
        Err(control::Error::Unsupported.into())
    );
    assert_eq!(client.chat.draft_text(draft), Some("still staged"));
    assert_eq!(client.chat.attempts().count(), 1);
    assert_eq!(lab.writes.borrow().len(), 1);
}

#[test]
fn malformed_and_oversized_terminal_results_are_rejected() {
    for bytes in [
        &b"error id=0 id=2568 msg=ok return_code=2"[..],
        b"error id=0 msg=ok msg=bad return_code=2",
        b"error id=0 msg=ok return_code=2 unexpected=1",
        b"error id=0 msg= return_code=2",
        b"error id=-1 msg=bad return_code=2",
        b"error id=4294967296 msg=bad return_code=2",
        b"error id=0 msg=ok return_code=4294967296",
        b"error id=0 msg=ok return_code=+2",
        b"error id=0 msg=ok return_code=0",
        b"error id=0 msg=ok return_code=2\r\n",
        b"error id=0 msg=\xff return_code=2",
        br"error id=0 msg=bad\q return_code=2",
    ] {
        assert_eq!(decode_outcome(bytes), Err(Error::Malformed));
    }

    let oversized_message = format!(
        "error id=0 msg={} return_code=2",
        "a".repeat(MAX_TEXT_BYTES + 1)
    );
    assert_eq!(
        decode_outcome(oversized_message.as_bytes()),
        Err(Error::Limit)
    );
    assert_eq!(
        decode_outcome(&vec![b'x'; MAX_OUTCOME_BYTES + 1]),
        Err(Error::Limit)
    );
}
