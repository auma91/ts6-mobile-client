use super::*;
use aes::Aes128;
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use p256::ecdsa::{
    signature::{digest::Digest, PrehashSignature},
    Signature,
};
use std::{cell::RefCell, num::NonZeroU16, task::Poll};
use ts6_command_frames::Position;
use ts6_session::{
    chat::{self, Membership, Peer},
    control::{
        AudioCapture, Capability, DenialReason, Evidence, Room, Target, Update, ACK_TIMEOUT_MS,
    },
    ports::KeyPort,
    roster::{
        decoder::{EnterViewBatch, EnterViewCommand},
        MemberId,
    },
    transport::{
        Attempt, AuthenticatedPeer, Backend, Driver, Event, Failure, FailureOrigin, Incoming,
        KeyRequest, PeerFingerprint, Phase as DriverPhase, VerifiedPeer, QUIT_TIMEOUT_MS,
    },
};

const ROOM: ChannelId = id(21);
const START: Position = Position {
    generation: 0,
    packet_id: 1,
};

const fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn binding(epoch: u64) -> Binding {
    Binding {
        session: 42,
        epoch,
        peer: ([192, 0, 2, 1], 9987).into(),
    }
}

fn frames(epoch: u64) -> CommandsWithAcks {
    CommandsWithAcks::new([epoch as u8; 64].into(), 7, START, START, START, START)
}

// Synthetic server direction with an independent header encoder.
fn packet(epoch: u64, number: u16, kind: u8, payload: &[u8]) -> Vec<u8> {
    type Sha256 = <Signature as PrehashSignature>::Digest;
    let mut digest = Sha256::new()
        .chain_update([0x30, kind & 15, 0, 0, 0, 0])
        .chain_update([epoch as u8; 64])
        .finalize();
    let [hi, lo] = number.to_be_bytes();
    digest[0] ^= hi;
    digest[1] ^= lo;
    let cipher = Eax::<Aes128, U8>::new_from_slice(&digest[..16]).unwrap();
    let header = [hi, lo, kind];
    let mut body = payload.to_vec();
    let tag = cipher
        .encrypt_in_place_detached(digest[16..].into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

#[derive(Clone, Copy)]
enum Fault {
    Block,
    Interrupt,
    Short,
    Lost,
    Cancel,
    Expire,
    MoveAtExpiry,
    CancelAtExpiry,
    RebindAtExpiry,
}

#[derive(Default)]
struct Lab {
    peer: RefCell<Option<VerifiedPeer>>,
    payloads: Payloads,
    binding: Cell<Option<Binding>>,
    route: Cell<Option<Route>>,
    now: Cell<u64>,
    input: Cell<Option<Vec<u8>>>,
    metadata: Cell<Option<Ingress>>,
    writes: RefCell<Vec<Vec<u8>>>,
    attempts: Cell<usize>,
    fault: Cell<Option<Fault>>,
    after_recv: Cell<Option<u64>>,
    quit_result: Cell<Option<Result<(), Failure>>>,
    turn: Cell<bool>,
    step: Cell<Option<Step>>,
    token: Cell<Option<SetupToken>>,
}

impl Clock for &Lab {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
}

impl Port for &Lab {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        Some((self.binding.get()?, Duration::from_millis(self.now.get())))
    }

    fn recv_from(&mut self, buf: &mut [u8], _cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
        if let Some(now) = self.after_recv.take() {
            self.now.set(now);
        }
        let packet = self.input.take().ok_or(io::ErrorKind::WouldBlock)?;
        buf[..packet.len()].copy_from_slice(&packet);
        Ok((packet.len(), binding(1).peer))
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, _cutoff: Duration) -> io::Result<usize> {
        assert_eq!(peer, binding(1).peer);
        self.attempts.set(self.attempts.get() + 1);
        match self.fault.take() {
            Some(Fault::Block) => return Err(io::ErrorKind::WouldBlock.into()),
            Some(Fault::Interrupt) => return Err(io::ErrorKind::Interrupted.into()),
            Some(Fault::Short) => return Ok(bytes.len() - 1),
            Some(Fault::Lost) => return Err(io::ErrorKind::ConnectionReset.into()),
            Some(Fault::Cancel) => self.binding.set(None),
            Some(Fault::Expire) => self.now.set(QUIT_TIMEOUT_MS),
            Some(Fault::MoveAtExpiry) => {
                self.now.set(QUIT_TIMEOUT_MS);
                let mut route = self.route.get().unwrap();
                route.room = id(22);
                self.route.set(Some(route));
            }
            Some(Fault::CancelAtExpiry) => {
                self.now.set(QUIT_TIMEOUT_MS);
                self.binding.set(None);
            }
            Some(Fault::RebindAtExpiry) => {
                self.now.set(QUIT_TIMEOUT_MS);
                self.binding.set(Some(binding(2)));
            }
            None => {}
        }
        self.writes.borrow_mut().push(bytes.to_vec());
        Ok(bytes.len())
    }
}

impl ChannelPort for &Lab {
    fn route(&mut self) -> Option<Route> {
        self.route.get()
    }

    fn ingress(&mut self) -> Option<Ingress> {
        self.metadata.get()
    }
}

// Test-only admission through the public Driver API. No key or device access.
impl KeyPort for Lab {
    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, Error> {
        Err(Error::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        self.peer
            .borrow()
            .as_ref()
            .filter(|peer| peer.matches(token))
            .map(|_| ())
            .ok_or(Failure::Authentication)
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, Error> {
        self.peer
            .borrow()
            .as_ref()
            .filter(|peer| request.matches(peer))
            .map(|_| id(2))
            .ok_or(Error::Unverified)
    }
}

struct Silent;

impl AudioSource for Silent {
    fn start(&mut self, _: AudioCapture) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    fn stop_and_purge(&mut self) {}
}

struct Link<'a> {
    binding: Binding,
    registration: Option<Registration>,
    context: Context,
    sequence: u64,
    channel: Option<Channel<&'a Lab>>,
    closing: Option<Closing<&'a Lab, &'a Lab>>,
}

impl<'a> Backend for &'a Lab {
    type Resolution = Attempt;
    type Connection = Link<'a>;
    type Request = Request;

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(
        &mut self,
        attempt: &mut Attempt,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*attempt, binding(attempt.epoch.get()).peer)))
    }

    fn acquire(&mut self, epoch: NonZeroU64, endpoint: SocketAddr) -> Result<Link<'a>, Failure> {
        let binding = binding(epoch.get());
        assert_eq!(endpoint, binding.peer);
        self.binding.set(Some(binding));
        Ok(Link {
            binding,
            registration: None,
            context: Context::new(id(1), id(2), epoch),
            sequence: 0,
            channel: None,
            closing: None,
        })
    }

    fn poll_peer(&mut self, link: &mut Link<'a>) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: link.context.epoch,
            server: link.context.server,
            endpoint: link.binding.peer,
            fingerprint: PeerFingerprint::new([5; 32]),
        }))
    }

    fn authenticate(&mut self, link: &mut Link<'a>, auth: &Authentication) -> Result<(), Failure> {
        self.token.set(Some(auth.token()));
        let mut registration = Registration::new(auth, link.binding).unwrap();
        assert_eq!(registration.reserve_code().unwrap().get(), 1);
        link.registration = Some(registration);
        Ok(())
    }

    fn bind_context(&mut self, link: &mut Link<'a>, issued: Context) {
        link.context = issued;
    }

    fn poll_frame(&mut self, link: &mut Link<'a>) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        if link.sequence < 2 {
            link.sequence += 1;
            return Poll::Ready(Ok(Frame {
                context: link.context,
                sequence: link.sequence,
                incoming: if link.sequence == 1 {
                    Incoming::Admitted
                } else {
                    Incoming::Synchronized(ROOM)
                },
            }));
        }
        if !self.turn.take() {
            return Poll::Pending;
        }
        if let Some(registration) = link.registration.take() {
            link.channel = Some(
                registration
                    .open(
                        link.context,
                        id(3),
                        self.payloads.clone(),
                        frames(link.binding.epoch),
                        Duration::from_secs(30),
                        *self,
                    )
                    .unwrap(),
            );
        }
        match link.channel.as_mut().unwrap().step() {
            Ok(Step::Outcome(frame)) => Poll::Ready(Ok(frame)),
            Ok(other) => {
                self.step.set(Some(other));
                Poll::Pending
            }
            Err(_) => Poll::Ready(Err((FailureOrigin::Bound(link.context), Failure::Lost))),
        }
    }

    fn send(&mut self, link: &mut Link<'a>, command: Command) -> Result<Request, Error> {
        link.channel
            .as_mut()
            .ok_or(Error::NotReady)?
            .send(command, self.route.get())
    }

    fn quit(&mut self, link: &mut Link<'a>, deadline: u64) -> Result<(), Failure> {
        let channel = link.channel.take().ok_or(Failure::Lost)?;
        link.closing = Some(channel.begin_quit(*self, deadline)?);
        Ok(())
    }

    fn poll_quit(&mut self, link: &mut Link<'a>) -> Poll<Result<(), Failure>> {
        let result = link.closing.as_mut().unwrap().poll_quit();
        if let Poll::Ready(outcome) = result {
            self.quit_result.set(Some(outcome));
        }
        result
    }
}

type TestDriver<'a> = RefCell<Driver<&'a Lab, &'a Lab>>;

fn admit(lab: &Lab, driver: &TestDriver<'_>, epoch: u64) -> Context {
    let candidate = Context::new(id(1), id(2), id(epoch));
    let mut driver = driver.borrow_mut();
    driver.start(candidate, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(candidate, binding(epoch).peer).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    lab.peer
        .replace(Some(driver.take_verified_peer(candidate).unwrap()));
    driver.authenticate(candidate, lab).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(ROOM)))));
    candidate
}

struct Client<'a, 'lab> {
    lab: &'lab Lab,
    driver: &'a TestDriver<'lab>,
    control: Control<&'a TestDriver<'lab>, Silent, &'lab Lab>,
    chat: Chat,
    roster: Roster,
}

impl<'a, 'lab> Client<'a, 'lab> {
    fn new(lab: &'lab Lab, driver: &'a TestDriver<'lab>) -> Self {
        let candidate = admit(lab, driver, 1);
        let control = Driver::ready(driver, candidate, lab, Silent, lab).unwrap();
        let mut client = Self {
            chat: Chat::new(&control, lab.payloads.clone()),
            roster: Roster::new(&control),
            control,
            driver,
            lab,
        };
        client.install();
        client
    }

    fn install(&mut self) {
        let context = self.control.snapshot().context;
        self.control
            .replace_tree(
                context,
                3,
                &[Room {
                    id: ROOM,
                    parent: None,
                    locked: false,
                    visible: Some(2),
                }],
            )
            .unwrap();
        self.membership(1, Capability::Available(Evidence::Synthetic));
        assert!(matches!(self.turn(), Step::IdleUntil(_)));
    }

    fn membership(&mut self, sequence: u64, send_channel: Capability) {
        let scope = self.chat.sync(&self.control).unwrap();
        self.chat
            .replace_membership(
                &self.control,
                scope,
                id(sequence),
                Membership {
                    local: id(7),
                    peers: &[Peer {
                        uid: id(99),
                        channel: Some(ROOM),
                        send_private: Capability::Unknown,
                    }],
                    send_server: Capability::Unknown,
                    send_channel,
                },
            )
            .unwrap();
        self.lab.route.set(Route::capture(
            self.lab.token.get().unwrap(),
            &mut self.chat,
            &self.control,
        ));
    }

    fn view(&mut self, seq: u64) -> Stamp {
        let stamp = Stamp {
            cursor: self.control.snapshot().cursor(),
            sequence: id(seq),
        };
        let payload = concat!(
            "notifycliententerview clid=7 ctid=21 client_nickname=Local ",
            "client_type=0 client_unique_identifier=local=|",
            "clid=9 ctid=21 client_nickname=Peer client_type=0 client_unique_identifier=peer="
        );
        self.roster
            .replace_from_enter_view(
                &self.control,
                EnterViewBatch {
                    stamp,
                    local_slot: NonZeroU16::new(7).unwrap(),
                    local_member: MemberId(id(7)),
                },
                [EnterViewCommand {
                    stamp,
                    payload: payload.as_bytes(),
                }],
                |uid| match uid {
                    "local=" => Some(MemberId(id(7))),
                    "peer=" => Some(MemberId(id(99))),
                    _ => None,
                },
            )
            .unwrap();
        stamp
    }

    fn send(&mut self, request: u64, text: &str) {
        let scope = self.chat.sync(&self.control).unwrap();
        let draft = self
            .chat
            .draft(&self.control, scope, Target::Channel(ROOM), text)
            .unwrap();
        self.chat
            .send(&mut self.control, draft, id(request))
            .unwrap();
    }

    fn outcome(&mut self) -> Outcome {
        self.chat.sync(&self.control).unwrap();
        self.chat.attempts().last().unwrap().outcome()
    }

    fn input(&self, bytes: Vec<u8>, sequence: u64) {
        self.lab.input.set(Some(bytes));
        self.lab.metadata.set(Some(Ingress {
            route: self.lab.route.get().unwrap(),
            sequence: id(sequence),
            chat_sequence: id(2),
            stamp: None,
        }));
    }

    fn poll(&self) -> Option<(Context, Event)> {
        self.lab.turn.set(true);
        self.driver.borrow_mut().poll()
    }

    fn turn(&self) -> Step {
        assert!(self.poll().is_none());
        self.lab.step.take().unwrap()
    }

    fn update(&mut self, sequence: u64, expected: Update) {
        let (context, Event::Update(seq, update)) = self.poll().unwrap() else {
            panic!("expected a command result");
        };
        assert_eq!(context, self.control.snapshot().context);
        assert_eq!((seq, update), (sequence, expected));
        self.control.update(context, seq, update).unwrap();
    }

    fn lost(&mut self) {
        let (context, Event::Failed(Failure::Lost)) = self.poll().unwrap() else {
            panic!("expected link loss");
        };
        self.control.update(context, 100, Update::Lost).unwrap();
    }
}

const OK: &[u8] = b"error id=0 msg=ok return_code=2";
const RECEIVE_ONLY: Capability =
    Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);
const DENIED: &[u8] = br"error id=2568 msg=not\sallowed return_code=2";
const NOTICE: &[u8] =
    br"notifytextmessage targetmode=2 msg=hello\sworld invokerid=9 invokername=P invokeruid=peer=";

#[test]
fn real_staged_text_and_authenticated_results_are_distinct_from_receipts() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(11, "hi | return_code=9");
    assert!(lab.writes.borrow().is_empty());
    assert!(matches!(client.turn(), Step::Progress));
    let mut expected = frames(1);
    let command = br"sendtextmessage targetmode=2 msg=hi\s\p\sreturn_code=9 return_code=2";
    assert!(lab.writes.borrow()[0] == expected.seal_command(command).unwrap()[0].as_bytes());

    client.input(packet(1, 1, 6, &[0, 1]), 4);
    assert!(matches!(client.turn(), Step::Progress));
    assert_eq!(client.outcome(), Outcome::Pending);
    let mut forged = packet(1, 1, 0x22, OK);
    forged[0] ^= 1;
    client.input(forged, 5);
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 1, 0x22, b"error id=0 msg=ok return_code=1"), 6);
    assert!(matches!(client.turn(), Step::Ignored(_)));
    assert_eq!(client.outcome(), Outcome::Pending);

    client.input(packet(1, 2, 0x22, DENIED), 12);
    client.update(12, Update::Ack(id(11), false));
    assert_eq!(client.outcome(), Outcome::Denied);
    client.send(12, "second");
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 2, 6, &[0, 2]), 13);
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 3, 0x22, OK), 14);
    assert!(matches!(client.turn(), Step::Ignored(_)));
    client.input(packet(1, 4, 0x22, b"error id=0 msg=ok return_code=3"), 15);
    client.update(15, Update::Ack(id(12), true));
    assert_eq!(client.outcome(), Outcome::Accepted);
    assert_eq!(client.chat.history().count(), 0);
}

#[test]
fn lost_outcome_after_receipt_is_uncertain_and_never_replayed() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, "once");
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 1, 6, &[0, 1]), 4);
    assert!(matches!(client.turn(), Step::Progress));
    lab.now.set(ACK_TIMEOUT_MS);
    client.control.tick();
    assert_eq!(client.outcome(), Outcome::Uncertain);
    assert!(matches!(client.turn(), Step::IdleUntil(_)));
    assert_eq!(lab.writes.borrow().len(), 1);
    client.input(packet(1, 1, 0x22, OK), 6);
    assert!(matches!(client.turn(), Step::Ignored(_)));
    assert_eq!(client.outcome(), Outcome::Uncertain);
}

#[test]
fn partially_written_text_cannot_be_confirmed_or_sent_after_cancel() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, &"x".repeat(600));
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 1, 0x22, OK), 4);
    assert!(matches!(client.turn(), Step::Ignored(_)));
    assert_eq!(client.outcome(), Outcome::Pending);
    lab.now.set(ACK_TIMEOUT_MS);
    client.control.tick();
    client.lost();
    assert_eq!(client.outcome(), Outcome::Uncertain);
    assert_eq!(lab.writes.borrow().len(), 2); // first fragment and reply ACK
}

#[test]
fn blocked_ack_keeps_original_roster_evidence_and_chat_sequence() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    let original = client.view(1);
    client.input(packet(1, 1, 0x22, NOTICE), 9);
    let mut metadata = lab.metadata.get().unwrap();
    metadata.stamp = Some(original);
    lab.metadata.set(Some(metadata));
    lab.fault.set(Some(Fault::Block));
    assert!(matches!(client.turn(), Step::BlockedUntil(_)));
    let newer = client.view(2);
    metadata.stamp = Some(newer);
    metadata.sequence = id(12);
    metadata.chat_sequence = id(3);
    lab.metadata.set(Some(metadata));
    lab.now.set(250);
    let Step::Notification(old) = client.turn() else {
        panic!("missing delayed notification");
    };
    assert_eq!(old.sequence(), id(9));
    assert_eq!(
        old.receive(&mut client.chat, &client.control, &mut client.roster),
        Err(wire::Error::UnmappedSender)
    );
    lab.input.set(Some(packet(1, 2, 0x22, NOTICE)));
    let Step::Notification(current) = client.turn() else {
        panic!("missing notification");
    };
    current
        .receive(&mut client.chat, &client.control, &mut client.roster)
        .unwrap();
    let message = client.chat.history().next().unwrap();
    assert_eq!(message.context(), client.control.snapshot().context);
    assert_eq!(message.sequence(), id(3));
    assert_eq!(message.sender(), id(99));
    assert_eq!(message.conversation(), Target::Channel(ROOM));
    assert!(message.text() == "hello world");
    assert_eq!(message.echo(), None);
    lab.input.set(Some(packet(1, 2, 0x22, NOTICE)));
    assert!(matches!(client.turn(), Step::Progress));
    assert_eq!(client.chat.history().count(), 1);
}

#[test]
fn expiry_while_applying_an_outcome_cannot_authorize_a_retry() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, "deadline");
    lab.now.set(ACK_TIMEOUT_MS - 2);
    assert!(matches!(client.turn(), Step::Progress));
    lab.now.set(ACK_TIMEOUT_MS - 1);
    client.input(packet(1, 1, 0x22, OK), 4);
    let Some((context, Event::Update(sequence, update))) = client.poll() else {
        panic!("missing correlated outcome");
    };
    assert_eq!(update, Update::Ack(id(1), true));
    assert_eq!(lab.writes.borrow().len(), 2); // text and the outcome's transport ACK
    lab.now.set(ACK_TIMEOUT_MS);
    assert_eq!(
        client.control.update(context, sequence, update),
        Err(Error::WrongTarget)
    );
    assert_eq!(client.outcome(), Outcome::Uncertain);
    lab.now.set(ACK_TIMEOUT_MS - 2 + 250);
    client.lost();
    assert_eq!(lab.writes.borrow().len(), 2);
    assert_eq!(client.outcome(), Outcome::Uncertain);
}

#[test]
fn a_fragmented_move_blocks_initial_and_repeat_text_writes() {
    for sent in [false, true] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.send(1, "old room");
        if sent {
            assert!(matches!(client.turn(), Step::Progress));
            lab.now.set(250);
        }
        client.input(packet(1, 1, 0x32, b"notifyclient"), 9);
        assert!(matches!(client.turn(), Step::Progress));
        assert!(matches!(client.turn(), Step::IdleUntil(_)));
        assert_eq!(lab.writes.borrow().len(), usize::from(sent) + 1);
        client.input(packet(1, 2, 0x32, b"moved clid=7 ctid=22"), 10);
        client.lost();
        assert_eq!(client.outcome(), Outcome::Uncertain);
        let writes = lab.writes.borrow();
        assert_eq!(writes.len(), usize::from(sent) + 2);
        assert!(writes[usize::from(sent)..]
            .iter()
            .all(|packet| packet[12] == 6));
    }
}

#[test]
fn a_fragmented_notification_allows_writes_only_after_classification() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, "same room");
    client.input(packet(1, 1, 0x32, &NOTICE[..8]), 9);
    assert!(matches!(client.turn(), Step::Progress));
    assert!(matches!(client.turn(), Step::IdleUntil(_)));
    client.input(packet(1, 2, 0x32, &NOTICE[8..]), 10);
    assert!(matches!(client.turn(), Step::Notification(_)));
    assert_eq!(lab.writes.borrow().len(), 2);
    assert!(matches!(client.turn(), Step::Progress));
    assert_eq!(lab.writes.borrow()[2][12], 0x22);
}

#[test]
fn same_room_revocation_stops_the_first_write_and_retries() {
    for already_sent in [false, true] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.send(1, "revoked");
        if already_sent {
            assert!(matches!(client.turn(), Step::Progress));
            lab.now.set(250);
        }
        client.membership(2, RECEIVE_ONLY);
        client.lost();
        assert_eq!(lab.writes.borrow().len(), usize::from(already_sent));
        assert_eq!(client.outcome(), Outcome::Uncertain);
    }
}

#[test]
fn receive_only_membership_still_allows_notifications_and_transport_acks() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    let stamp = client.view(1);
    client.membership(2, RECEIVE_ONLY);
    client.input(packet(1, 1, 0x22, NOTICE), 4);
    lab.metadata.set(Some(Ingress {
        stamp: Some(stamp),
        chat_sequence: id(3),
        ..lab.metadata.get().unwrap()
    }));
    let Step::Notification(notification) = client.turn() else {
        panic!("missing receive-only notification");
    };
    notification
        .receive(&mut client.chat, &client.control, &mut client.roster)
        .unwrap();
    assert_eq!(client.chat.history().next().unwrap().sender(), id(99));
    assert_eq!(lab.writes.borrow().len(), 1);
    assert_eq!(lab.writes.borrow()[0][12], 6);
    assert!(matches!(client.turn(), Step::IdleUntil(_)));
}

#[test]
fn outcome_before_transport_drain_does_not_cancel_or_retake_text() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, "first");
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 1, 0x22, OK), 4);
    client.update(4, Update::Ack(id(1), true));
    assert_eq!(client.outcome(), Outcome::Accepted);

    let scope = client.chat.sync(&client.control).unwrap();
    let draft = client
        .chat
        .draft(&client.control, scope, Target::Channel(ROOM), "next")
        .unwrap();
    assert_eq!(
        client.chat.send(&mut client.control, draft, id(2)),
        Err(chat::Error::Control(Error::Busy))
    );
    client.input(packet(1, 1, 6, &[0, 1]), 5);
    assert!(matches!(client.turn(), Step::Progress));
    client.chat.send(&mut client.control, draft, id(2)).unwrap();
    assert!(matches!(client.turn(), Step::Progress));
    assert_eq!(lab.writes.borrow().len(), 3);
}

#[test]
fn reconnect_rejects_queued_notifications_and_old_results_with_reused_numbers() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    let old = lab.route.get().unwrap();
    let view = client.view(1);
    client.input(packet(1, 1, 0x22, NOTICE), 4);
    lab.metadata.set(Some(Ingress {
        stamp: Some(view),
        ..lab.metadata.get().unwrap()
    }));
    let Step::Notification(delayed) = client.turn() else {
        panic!("expected original notification");
    };
    client.send(1, "old");
    lab.binding.set(None);
    client.lost();
    assert_eq!(client.outcome(), Outcome::Uncertain);
    assert_eq!(lab.writes.borrow().len(), 1); // only the notification ACK

    let candidate = admit(&lab, &driver, 2);
    client
        .chat
        .reconnect_driver(&mut client.control, &driver, candidate, &lab)
        .unwrap();
    client.roster = Roster::new(&client.control);
    client.install();
    client.view(1);
    assert_eq!(
        delayed.receive(&mut client.chat, &client.control, &mut client.roster),
        Err(wire::Error::Chat(chat::Error::Control(Error::Stale)))
    );
    assert_eq!(client.chat.history().count(), 0);
    client.send(1, "new");
    assert!(matches!(client.turn(), Step::Progress));
    let current = lab.route.get().unwrap();
    for route in [
        old,
        Route {
            setup: old.setup,
            ..current
        },
        Route {
            context: old.context,
            ..current
        },
    ] {
        client.input(packet(2, 1, 0x22, OK), 10);
        lab.metadata.set(Some(Ingress {
            route,
            ..lab.metadata.get().unwrap()
        }));
        assert!(matches!(client.turn(), Step::Progress));
    }
    client.input(packet(1, 1, 0x22, OK), 11);
    assert!(matches!(client.turn(), Step::Progress));
    assert_eq!(client.outcome(), Outcome::Pending);
    assert_eq!(lab.writes.borrow().len(), 2);
    client.input(packet(2, 1, 0x22, DENIED), 12);
    client.update(12, Update::Ack(id(1), false));
    assert_eq!(client.outcome(), Outcome::Denied);
}

#[test]
fn queued_send_dies_on_peer_change_or_departure_and_return() {
    for change_peer in [true, false] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.send(1, "queued");
        if change_peer {
            let mut changed = binding(1);
            changed.peer.set_port(9988);
            lab.binding.set(Some(changed));
        } else {
            let context = client.control.snapshot().context;
            client
                .control
                .update(context, 4, Update::Placement(id(22)))
                .unwrap();
            client
                .control
                .update(context, 5, Update::Placement(ROOM))
                .unwrap();
            lab.route.set(Route::capture(
                lab.token.get().unwrap(),
                &mut client.chat,
                &client.control,
            ));
        }
        client.lost();
        assert!(lab.writes.borrow().is_empty());
        assert_eq!(client.outcome(), Outcome::Uncertain);
    }
}

#[test]
fn exhausted_transport_retries_are_byte_identical_and_leave_uncertainty() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, "once");
    for now in [0, 250, 500] {
        lab.now.set(now);
        assert!(matches!(client.turn(), Step::Progress));
    }
    lab.now.set(750);
    client.lost();
    let writes = lab.writes.borrow();
    assert_eq!(writes.len(), 3);
    assert!(writes.iter().all(|packet| packet == &writes[0]));
    assert_eq!(client.outcome(), Outcome::Uncertain);
}

#[test]
fn withdrawn_route_rejects_before_taking_the_draft() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    let route = lab.route.take().unwrap();
    let draft = client
        .chat
        .draft(&client.control, route.scope, Target::Channel(ROOM), "keep")
        .unwrap();
    assert_eq!(
        client.chat.send(&mut client.control, draft, id(1)),
        Err(chat::Error::Control(Error::Closed))
    );
    assert!(client.chat.draft_text(draft) == Some("keep"));
    assert_eq!(client.chat.attempts().count(), 0);
    assert!(lab.writes.borrow().is_empty());
}

#[test]
fn quit_keeps_the_chat_cursor_and_ledger_and_only_its_result_confirms_acceptance() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    client.send(1, "hi");
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 1, 6, &[0, 1]), 4);
    assert!(matches!(client.turn(), Step::Progress));
    client.input(packet(1, 1, 0x22, OK), 5);
    client.update(5, Update::Ack(id(1), true));
    client.membership(2, RECEIVE_ONLY);
    client.control.close();
    client.control.close();
    assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
    let mut expected = CommandsWithAcks::new(
        [1; 64].into(),
        7,
        START,
        Position {
            packet_id: 2,
            ..START
        },
        START,
        START,
    );
    let quit = b"clientdisconnect reasonid=8 reasonmsg=Shutdown return_code=3";
    assert_eq!(lab.writes.borrow().len(), 3);
    assert!(lab.writes.borrow()[2] == expected.seal_command(quit).unwrap()[0].as_bytes());

    lab.now.set(500); // past normal retransmission
    assert!(driver.borrow_mut().poll().is_none());
    assert_eq!(lab.attempts.get(), 3);
    let done = b"error id=0 msg=ok return_code=3";
    let mut forged = packet(1, 2, 0x22, done);
    forged[0] ^= 1;
    for (sequence, bytes) in [
        (6, packet(1, 2, 6, &[0, 2])),
        (7, forged),
        (8, packet(1, 2, 0x22, OK)),
        (
            9,
            packet(1, 3, 0x22, b"error id=0 msg=ok return_code=3 return_code=3"),
        ),
        (10, packet(1, 4, 0x22, NOTICE)),
    ] {
        client.input(bytes, sequence);
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
        assert_eq!(lab.quit_result.get(), None);
    }
    client.input(packet(1, 5, 0x22, done), 11);
    assert!(driver.borrow_mut().poll().is_none());
    assert_eq!(lab.quit_result.get(), Some(Ok(())));
    assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
    assert!(lab.writes.borrow()[3..].iter().all(|p| p[12] == 6));
}

#[test]
fn close_never_steps_a_sealed_chat_batch_or_skips_its_positions() {
    for sent in [false, true] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.send(1, "once");
        if sent {
            assert!(matches!(client.turn(), Step::Progress));
            lab.now.set(250);
        }
        client.control.close();
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        assert_eq!(lab.attempts.get(), usize::from(sent));
    }
}

#[test]
fn queued_result_blocked_ack_or_partial_response_cannot_cross_the_quit_write() {
    enum Input {
        Queued,
        Blocked,
        Prefix,
    }
    for input in [Input::Queued, Input::Blocked, Input::Prefix] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        match input {
            Input::Queued => client.input(packet(1, 1, 0x22, OK), 4),
            Input::Blocked => {
                client.input(packet(1, 1, 0x22, OK), 4);
                lab.fault.set(Some(Fault::Block));
                assert!(matches!(client.turn(), Step::BlockedUntil(_)));
            }
            Input::Prefix => {
                client.input(packet(1, 1, 0x32, b"error id=0 "), 4);
                assert!(matches!(client.turn(), Step::Progress));
            }
        }
        let before = lab.attempts.get();
        client.control.close();
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        assert_eq!(lab.quit_result.get(), None);
        assert_eq!(lab.attempts.get(), before);
    }
}

#[test]
fn ambiguous_or_invalidated_quit_write_ends_the_attempt() {
    for fault in [
        Fault::Block,
        Fault::Interrupt,
        Fault::Short,
        Fault::Lost,
        Fault::Cancel,
        Fault::Expire,
    ] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        lab.fault.set(Some(fault));
        client.control.close();
        client.control.close();
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        client.input(packet(1, 1, 0x22, OK), 4);
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(lab.quit_result.get(), None);
        assert_eq!(lab.attempts.get(), 1);
    }
}

#[test]
fn expired_or_withdrawn_authority_blocks_quit_and_reply_ack() {
    let revoke: [fn(&Lab); 4] = [
        |lab| lab.after_recv.set(Some(QUIT_TIMEOUT_MS)),
        |lab| lab.route.set(None),
        |lab| lab.binding.set(Some(binding(2))),
        |lab| {
            let route = lab.route.get().unwrap();
            lab.route.set(Some(Route {
                room: id(22),
                ..route
            }));
        },
    ];
    for written in [false, true] {
        for withdraw in revoke {
            let lab = Lab::default();
            let driver = RefCell::new(Driver::new(&lab, &lab));
            let mut client = Client::new(&lab, &driver);
            if written {
                client.control.close();
                client.input(packet(1, 1, 0x22, OK), 4);
            }
            withdraw(&lab);
            if written {
                assert!(driver.borrow_mut().poll().is_none());
            } else {
                client.control.close();
            }
            assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
            assert_ne!(lab.quit_result.get(), Some(Ok(())));
            assert_eq!(lab.attempts.get(), usize::from(written));
        }
    }
}

#[test]
fn final_quit_denial_survives_expired_or_blocked_ack_and_prevents_restart() {
    for fault in [None, Some(Fault::Expire), Some(Fault::Block)] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        let context = client.control.snapshot().context;
        client.control.close();
        lab.now.set(QUIT_TIMEOUT_MS - 1);
        client.input(packet(1, 1, 0x22, DENIED), 4);
        let expired_on_read = fault.is_none();
        if expired_on_read {
            lab.after_recv.set(Some(QUIT_TIMEOUT_MS));
        }
        lab.fault.set(fault);
        assert!(matches!(
            driver.borrow_mut().poll(),
            Some((owner, Event::Failed(Failure::Protocol))) if owner == context
        ));
        assert_eq!(lab.attempts.get(), if expired_on_read { 1 } else { 2 });
        assert_eq!(lab.quit_result.get(), Some(Err(Failure::Protocol)));
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        let next = Context::new(context.server, context.identity, id(2));
        assert_eq!(
            driver.borrow_mut().start(next, None),
            Err(Failure::Protocol)
        );
    }
}

#[test]
fn expired_receive_cannot_confirm_success_or_promote_an_unmatched_denial() {
    for (response, sequence) in [
        (OK, 4),
        (DENIED, 3),
        (b"error id=1 msg=other return_code=1".as_slice(), 4),
    ] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.control.close();
        lab.now.set(QUIT_TIMEOUT_MS - 1);
        client.input(packet(1, 1, 0x22, response), sequence);
        lab.after_recv.set(Some(QUIT_TIMEOUT_MS));
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(lab.attempts.get(), 1);
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        assert_eq!(lab.quit_result.get(), Some(Err(Failure::Timeout)));
    }
}

#[test]
fn final_ack_never_releases_late_success_or_an_unowned_denial() {
    let other = b"error id=1 msg=other return_code=1";
    for (response, sequence, fault, expected) in [
        (OK, 4, Fault::Expire, Failure::Timeout),
        (DENIED, 4, Fault::MoveAtExpiry, Failure::Lost),
        (DENIED, 4, Fault::CancelAtExpiry, Failure::Lost),
        (DENIED, 4, Fault::RebindAtExpiry, Failure::Stale),
        (DENIED, 3, Fault::Expire, Failure::Timeout),
        (other, 4, Fault::Expire, Failure::Timeout),
    ] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.control.close();
        lab.now.set(QUIT_TIMEOUT_MS - 1);
        client.input(packet(1, 1, 0x22, response), sequence);
        lab.fault.set(Some(fault));
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(lab.attempts.get(), 2);
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        assert_eq!(lab.quit_result.get(), Some(Err(expected)));
    }
}

#[test]
fn blocked_reply_keeps_its_origin_and_cancellation_during_ack_wins() {
    for cancel in [false, true] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.control.close();
        client.input(packet(1, 1, 0x22, OK), 4);
        lab.fault.set(Some(Fault::Block));
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
        assert_eq!(lab.quit_result.get(), None);
        lab.metadata.set(None);
        lab.now.set(250);
        if cancel {
            lab.fault.set(Some(Fault::Cancel));
        }
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
        let expected = if cancel { Err(Failure::Lost) } else { Ok(()) };
        assert_eq!(lab.quit_result.get(), Some(expected));
        assert_eq!(lab.attempts.get(), 3); // quit and two ACK attempts
        assert_eq!(lab.writes.borrow()[1][12], 6);
    }
}

#[test]
fn original_session_deadline_still_bounds_a_longer_quit_drain() {
    let lab = Lab::default();
    let driver = RefCell::new(Driver::new(&lab, &lab));
    let mut client = Client::new(&lab, &driver);
    lab.now.set(29_999);
    client.control.close();
    assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
    client.input(packet(1, 1, 0x22, OK), 4);
    lab.after_recv.set(Some(30_000));
    assert!(driver.borrow_mut().poll().is_none());
    assert_eq!(lab.quit_result.get(), Some(Err(Failure::Timeout)));
    assert_eq!(lab.attempts.get(), 1);
    assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
}

#[test]
fn stale_ingress_cannot_confirm_quit_and_a_matching_denial_is_terminal() {
    for denied in [false, true] {
        let lab = Lab::default();
        let driver = RefCell::new(Driver::new(&lab, &lab));
        let mut client = Client::new(&lab, &driver);
        client.input(packet(1, 1, 0x22, NOTICE), 8);
        assert!(matches!(client.turn(), Step::Notification(_)));
        client.control.close();
        client.input(packet(1, 2, 0x22, OK), 9);
        let mut stale = lab.metadata.get().unwrap();
        stale.route.room = id(22);
        lab.metadata.set(Some(stale));
        assert!(driver.borrow_mut().poll().is_none());
        assert_eq!(driver.borrow().phase(), DriverPhase::Closing);
        assert_eq!(lab.attempts.get(), 2);
        if denied {
            client.input(packet(1, 2, 0x22, DENIED), 10);
            assert!(matches!(
                driver.borrow_mut().poll(),
                Some((_, Event::Failed(Failure::Protocol)))
            ));
            assert_eq!(lab.quit_result.get(), Some(Err(Failure::Protocol)));
        } else {
            client.input(packet(1, 2, 0x22, OK), 8);
            assert!(driver.borrow_mut().poll().is_none());
            assert_eq!(lab.quit_result.get(), Some(Err(Failure::Stale)));
        }
        assert_eq!(driver.borrow().phase(), DriverPhase::Closed);
    }
}
