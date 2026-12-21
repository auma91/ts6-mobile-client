use super::{
    AuthenticatedNotification, ChannelTextError, Error, Membership, Payloads, Peer,
    RosterChannelNotification, Session, TextAccess, TextDestination, View,
};
use crate::roster::{EnterViewBatch, EnterViewCommand, EnterViewError, MemberId, Stamp};
use crate::{Command, Context, Error as ControlError, ReceiptId, Room, Update};
use std::cell::{Cell, RefCell};
use std::net::SocketAddr;
use std::num::{NonZeroU16, NonZeroU64 as Id};
use std::task::Poll;
use ts6_session::chat::wire::outcome::{AuthenticatedOutcome, ChannelTextRequest, CommandOutcomes};
use ts6_session::control::{
    Capability, DenialReason, Evidence, Outcome, Permissions, Phase, Target,
};
use ts6_session::ports::mock::{FakeClock, MockAudio};
use ts6_session::ports::KeyPort;
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
    Frame, Incoming, KeyRequest, PeerFingerprint, SetupToken, VerifiedPeer,
};

const fn id(value: u64) -> Id {
    Id::new(value).unwrap()
}

const ROOM: Id = id(21);
const LOCAL: Id = id(101);
const PEER: Id = id(102);
const REPLACEMENT: Id = id(103);
const CHANNEL: Target = Target::Channel(ROOM);
const ALLOW: Capability = Capability::Available(Evidence::Synthetic);
const DENY: Capability = Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);
const LOCAL_ROW: &[u8] = b"notifycliententerview clid=7 ctid=21 client_type=0 client_nickname=Local client_unique_identifier=local=";
const PEER_ROW: &[u8] = br"notifycliententerview clid=9 ctid=21 client_type=0 client_nickname=Peer client_unique_identifier=fixture\/peer=";
const REPLACEMENT_ROW: &[u8] = b"notifycliententerview clid=9 ctid=21 client_type=0 client_nickname=Peer client_unique_identifier=replacement=";
const PEER_NOTICE: &[u8] = br"notifytextmessage targetmode=2 msg=hello\sroom invokerid=9 invokername=Peer invokeruid=fixture\/peer=";
const SLOT_NOTICE: &[u8] = b"notifytextmessage targetmode=2 msg=hello invokerid=9 invokername=Peer";
const ACCEPT: &[u8] = b"error id=0 msg=ok return_code=2";

fn endpoint() -> SocketAddr {
    ([192, 0, 2, 7], 9987).into()
}

#[derive(Default)]
struct Wire {
    payloads: Payloads,
    origin: Cell<Option<(SetupToken, Context)>>,
    input: Cell<Option<Input>>,
    writes: RefCell<Vec<Vec<u8>>>,
}

enum Input {
    Frame(Frame),
    Outcome(AuthenticatedOutcome<'static>),
}

struct Link {
    epoch: Id,
    tracker: Option<(SetupToken, CommandOutcomes)>,
}

impl Backend for &Wire {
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
        Poll::Ready(Ok((*attempt, endpoint())))
    }

    fn acquire(&mut self, epoch: Id, address: SocketAddr) -> Result<Link, Failure> {
        assert_eq!(address, endpoint());
        Ok(Link {
            epoch,
            tracker: None,
        })
    }

    fn poll_peer(&mut self, link: &mut Link) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: link.epoch,
            endpoint: endpoint(),
            server: id(1),
            fingerprint: PeerFingerprint::new([5; 32]),
        }))
    }

    fn authenticate(&mut self, link: &mut Link, auth: &Authentication) -> Result<(), Failure> {
        let token = auth.token();
        let mut tracker = CommandOutcomes::new(token);
        // Another command owns the first code on this setup.
        assert_eq!(tracker.reserve_code().unwrap().get(), 1);
        link.tracker = Some((token, tracker));
        Ok(())
    }

    fn bind_context(&mut self, link: &mut Link, context: Context) {
        let (token, tracker) = link.tracker.as_mut().unwrap();
        tracker.bind_context(context).unwrap();
        self.origin.set(Some((*token, context)));
    }

    fn poll_frame(&mut self, link: &mut Link) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        let frame = match self.input.take() {
            Some(Input::Frame(frame)) => Some(frame),
            Some(Input::Outcome(outcome)) => {
                link.tracker.as_mut().unwrap().1.receive(outcome).unwrap()
            }
            None => None,
        };
        frame.map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }

    fn send(
        &mut self,
        link: &mut Link,
        command: Command,
    ) -> Result<ChannelTextRequest, ControlError> {
        link.tracker.as_mut().unwrap().1.write_channel_text(
            &self.payloads,
            command,
            Some(ROOM),
            |bytes| {
                self.writes.borrow_mut().push(bytes.to_vec());
                Ok(())
            },
        )
    }

    fn quit(&mut self, _: &mut Link, _: u64) -> Result<(), Failure> {
        Ok(())
    }

    fn poll_quit(&mut self, _: &mut Link) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

struct Keys(VerifiedPeer);

impl KeyPort for Keys {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, ControlError> {
        Err(ControlError::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        self.0.matches(token).then_some(()).ok_or(Failure::Stale)
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<Id, ControlError> {
        request
            .matches(&self.0)
            .then_some(id(2))
            .ok_or(ControlError::Stale)
    }
}

type Port<'a> = RefCell<Driver<&'a Wire, FakeClock>>;

struct Client<'port, 'wire> {
    port: &'port Port<'wire>,
    wire: &'wire Wire,
    session: Session<&'port Port<'wire>, MockAudio, FakeClock>,
}

impl<'port, 'wire> Client<'port, 'wire> {
    fn open(port: &'port Port<'wire>, wire: &'wire Wire) -> Self {
        let (candidate, keys) = Self::synchronize(port, wire, 1);
        let session = Session::open_driver(
            port,
            candidate,
            &keys,
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        session.enable_chat(wire.payloads.clone()).unwrap();
        let client = Self {
            port,
            wire,
            session,
        };
        client.install_tree();
        client
    }

    fn synchronize(port: &Port<'_>, wire: &Wire, epoch: u64) -> (Context, Keys) {
        let mut driver = port.borrow_mut();
        let candidate = Context::new(id(1), id(2), id(epoch));
        driver.start(candidate, None).unwrap();
        assert!(
            matches!(driver.poll(), Some((context, Event::Resolved(address)))
            if context == candidate && address == endpoint())
        );
        driver.approve(candidate, endpoint()).unwrap();
        assert!(matches!(driver.poll(), Some((context, Event::Verified)) if context == candidate));
        let keys = Keys(driver.take_verified_peer(candidate).unwrap());
        driver.authenticate(candidate, &keys).unwrap();
        for (sequence, incoming, expected) in [
            (1, Incoming::Admitted, Event::Admitted),
            (2, Incoming::Synchronized(ROOM), Event::Ready(ROOM)),
        ] {
            wire.input.set(Some(Input::Frame(Frame {
                context: candidate,
                sequence,
                incoming,
            })));
            assert!(driver.poll() == Some((candidate, expected)));
        }
        (candidate, keys)
    }

    fn install_tree(&self) {
        self.session
            .replace_tree(
                self.session.snapshot().context,
                3,
                &[Room {
                    id: ROOM,
                    parent: None,
                    locked: false,
                    visible: Some(2),
                }],
            )
            .unwrap();
    }

    fn install_roster(&self, sequence: u64, peer_row: &[u8]) -> Stamp {
        let stamp = Stamp {
            cursor: self.session.snapshot().cursor(),
            sequence: id(sequence),
        };
        self.session
            .replace_roster_from_enter_view(
                EnterViewBatch {
                    stamp,
                    local_slot: NonZeroU16::new(7).unwrap(),
                    local_member: MemberId(LOCAL),
                },
                [LOCAL_ROW, peer_row].map(|payload| EnterViewCommand { stamp, payload }),
                |uid| match uid {
                    "local=" => Some(MemberId(LOCAL)),
                    "fixture/peer=" => Some(MemberId(PEER)),
                    "replacement=" => Some(MemberId(REPLACEMENT)),
                    _ => None,
                },
            )
            .unwrap();
        stamp
    }

    fn authorize(&self, sequence: u64, peer: Id) {
        self.session
            .replace_chat_membership(
                self.view().scope,
                id(sequence),
                Membership {
                    local: LOCAL,
                    peers: &[Peer {
                        uid: peer,
                        channel: Some(ROOM),
                        send_private: DENY,
                    }],
                    send_server: DENY,
                    send_channel: ALLOW,
                },
            )
            .unwrap();
    }

    fn view(&self) -> View {
        self.session
            .chat_view(self.session.snapshot().cursor())
            .unwrap()
    }

    fn draft(&self, text: &str) -> Id {
        self.session
            .draft_chat(self.view().scope, CHANNEL, text)
            .unwrap()
    }

    fn notice(
        &self,
        stamp: Stamp,
        sequence: u64,
        bytes: &'static [u8],
    ) -> RosterChannelNotification<'static> {
        let route = self.session.channel_text_route().unwrap();
        RosterChannelNotification::at_ingress(
            AuthenticatedNotification {
                context: route.context(),
                scope: route.scope(),
                sequence: id(sequence),
                bytes,
            },
            Some(stamp),
        )
    }

    fn outcome(
        &self,
        (setup, context): (SetupToken, Context),
        sequence: u64,
        bytes: &'static [u8],
    ) -> Option<Update> {
        self.poll(Input::Outcome(AuthenticatedOutcome {
            setup,
            context,
            sequence: id(sequence),
            bytes,
        }))
    }

    fn update(&self, sequence: u64, update: Update) {
        assert_eq!(
            self.poll(Input::Frame(Frame {
                context: self.session.snapshot().context,
                sequence,
                incoming: Incoming::Update(update),
            })),
            Some(update)
        );
    }

    fn poll(&self, input: Input) -> Option<Update> {
        self.wire.input.set(Some(input));
        let (context, event) = self.port.borrow_mut().poll()?;
        let Event::Update(sequence, update) = event else {
            panic!("expected Driver update")
        };
        self.session.update(context, sequence, update).unwrap();
        Some(update)
    }

    fn receipt(&self, receipt: ReceiptId) -> Outcome {
        self.session
            .recover()
            .terminal_receipts
            .iter()
            .find(|entry| entry.identity() == receipt)
            .unwrap()
            .outcome
    }
}

#[test]
fn text_destination_reads_live_chat_membership_at_the_same_cursor() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let client = Client::open(&port, &wire);
    let scope = client.view().scope;
    let session = &client.session;
    let before = session.snapshot();
    let sample = |target| session.text_destination(scope, target).unwrap();

    assert_eq!(sample(CHANNEL).access, TextAccess::Unknown);
    client.authorize(1, PEER);
    assert_eq!(
        sample(CHANNEL),
        TextDestination {
            target: CHANNEL,
            actual_channel: ROOM,
            access: TextAccess::Allowed,
        }
    );
    assert_eq!(sample(Target::Server).access, TextAccess::Denied);
    assert_eq!(sample(Target::Peer(PEER)).access, TextAccess::Denied);
    assert_eq!(
        sample(Target::Channel(id(22))).access,
        TextAccess::MembershipRequired
    );
    session.invalidate_chat_membership(scope, id(2)).unwrap();
    assert_eq!(sample(CHANNEL).access, TextAccess::Unknown);
    assert_eq!(session.snapshot(), before);
    assert!(wire.writes.borrow().is_empty());

    client.update(4, Update::Placement(id(22)));
    assert_eq!(
        session.text_destination(scope, CHANNEL),
        Err(ControlError::Stale.into())
    );
    let scope = client.view().scope;
    let fresh = session.text_destination(scope, CHANNEL).unwrap();
    assert_eq!(fresh.actual_channel, id(22));
    assert_eq!(fresh.access, TextAccess::MembershipRequired);
}

#[test]
fn native_channel_text_writes_correlates_and_receives_without_an_echo() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let client = Client::open(&port, &wire);
    client.update(
        4,
        Update::Permissions(
            ROOM,
            Permissions {
                talk: DENY,
                ..Permissions::default()
            },
        ),
    );
    let stamp = client.install_roster(1, PEER_ROW);
    let roster = client.session.roster_snapshot(stamp.cursor).unwrap();
    assert_eq!(roster.talk, DENY);
    let membership = roster.membership.unwrap();
    assert_eq!(membership.local, MemberId(LOCAL));
    assert_eq!(membership.members[1].id, MemberId(PEER));

    let draft = client.draft("meet | here");
    assert_eq!(
        client.session.send_chat(draft, id(1)),
        Err(Error::Control(ControlError::Unverified))
    );
    assert!(wire.writes.borrow().is_empty());
    client.authorize(1, PEER);
    let receipt = client.session.send_chat(draft, id(1)).unwrap();
    assert_eq!(wire.writes.borrow().len(), 1);
    assert_eq!(
        wire.writes.borrow()[0].as_slice(),
        br"sendtextmessage targetmode=2 msg=meet\s\p\shere return_code=2"
    );
    assert_eq!(client.view().attempts[0].receipt.outcome, Outcome::Pending);
    assert!(client.view().messages.is_empty());

    let origin = wire.origin.get().unwrap();
    assert_eq!(
        client.outcome(origin, 5, b"error id=0 msg=ok return_code=1"),
        None
    );
    assert_eq!(client.view().attempts[0].receipt.outcome, Outcome::Pending);
    assert_eq!(
        client.outcome(origin, 6, ACCEPT),
        Some(Update::Ack(receipt.request, true))
    );
    assert_eq!(client.receipt(receipt), Outcome::Accepted);
    let accepted = client.view();
    assert!(accepted.messages.is_empty());
    assert_eq!(accepted.attempts[0].receipt.identity(), receipt);
    assert_eq!(accepted.attempts[0].receipt.outcome, Outcome::Accepted);
    assert_eq!(accepted.attempts[0].echo_sequence, None);
    client
        .session
        .subscribe()
        .unwrap()
        .acknowledge_receipt(receipt)
        .unwrap();

    let cursor = client.session.snapshot().cursor();
    let route = client.session.channel_text_route().unwrap();
    assert_eq!(route.context(), origin.1);
    assert_eq!(route.channel(), ROOM);
    assert!(route.can_send());
    client
        .session
        .receive_roster_channel_text(client.notice(stamp, 2, PEER_NOTICE))
        .unwrap();
    let view = client.session.chat_view(cursor).unwrap();
    assert_eq!(view.messages.len(), 1);
    let message = &view.messages[0];
    assert_eq!(message.context, origin.1);
    assert_eq!(message.sequence, id(2));
    assert_eq!((message.sender, message.conversation), (PEER, CHANNEL));
    assert_eq!(message.text, "hello room");
    assert_eq!(message.echo, None);
    assert!(!format!("{view:?}").contains("hello room"));
    assert_eq!(view.accepted_without_echo[0].receipt.identity(), receipt);
    assert_eq!(client.session.roster_snapshot(cursor).unwrap().talk, DENY);

    let denied = client
        .session
        .send_chat(client.draft("denied text"), id(2))
        .unwrap();
    assert_eq!(
        wire.writes.borrow()[1].as_slice(),
        br"sendtextmessage targetmode=2 msg=denied\stext return_code=3"
    );
    assert_eq!(
        client.outcome(
            origin,
            7,
            br"error id=2568 msg=permission\sdenied return_code=3"
        ),
        Some(Update::Ack(denied.request, false))
    );
    assert_eq!(client.receipt(denied), Outcome::Denied);
    let view = client.view();
    assert_eq!(view.attempts[0].receipt.identity(), denied);
    assert_eq!(view.attempts[0].receipt.outcome, Outcome::Denied);
    assert_eq!(view.messages.len(), 1);
}

#[test]
fn native_channel_text_keeps_original_evidence_across_loss_and_slot_reuse() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let client = Client::open(&port, &wire);
    let original = client.install_roster(1, PEER_ROW);
    client.authorize(1, PEER);
    let during_loss = client.notice(original, 2, SLOT_NOTICE);
    let after_reconnect = client.notice(original, 3, SLOT_NOTICE);
    let unanswered = client
        .session
        .send_chat(client.draft("in flight"), id(1))
        .unwrap();
    let old_origin = wire.origin.get().unwrap();
    client.update(4, Update::Lost);
    assert_eq!(client.session.snapshot().view.phase, Phase::Reconnecting);
    assert!(client.session.channel_text_route().is_none());
    assert_eq!(
        client.session.receive_roster_channel_text(during_loss),
        Err(ChannelTextError::Chat(ControlError::Stale.into()))
    );
    assert_eq!(client.receipt(unanswered), Outcome::Uncertain);

    let (candidate, keys) = Client::synchronize(&port, &wire, 2);
    client
        .session
        .reconnect_driver(&port, candidate, &keys)
        .unwrap();
    let fresh = client.session.snapshot().cursor();
    assert_ne!(fresh.context, old_origin.1);
    let route = client.session.channel_text_route().unwrap();
    assert_eq!(route.context(), fresh.context);
    assert!(!route.can_send());
    assert!(client
        .session
        .roster_snapshot(fresh)
        .unwrap()
        .membership
        .is_none());
    client.install_tree();
    assert_eq!(
        client.session.replace_roster_from_enter_view(
            EnterViewBatch {
                stamp: original,
                local_slot: NonZeroU16::new(7).unwrap(),
                local_member: MemberId(LOCAL)
            },
            [EnterViewCommand {
                stamp: original,
                payload: LOCAL_ROW
            }],
            |_| panic!("stale view must not reach the trusted lookup"),
        ),
        Err(EnterViewError::Roster(crate::roster::Error::Stale))
    );
    let old_slot = client.install_roster(1, PEER_ROW);
    client.authorize(1, PEER);
    let resent = client
        .session
        .send_chat(client.draft("fresh write"), id(1))
        .unwrap();
    let origin = wire.origin.get().unwrap();
    assert_eq!(client.outcome(old_origin, 5, ACCEPT), None);
    assert_eq!(client.outcome((old_origin.0, origin.1), 5, ACCEPT), None);
    assert!(client
        .view()
        .attempts
        .iter()
        .any(|attempt| attempt.receipt.identity() == resent
            && attempt.receipt.outcome == Outcome::Pending));
    assert_eq!(
        client.outcome(origin, 6, ACCEPT),
        Some(Update::Ack(resent.request, true))
    );
    assert_eq!(client.receipt(unanswered), Outcome::Uncertain);
    assert_eq!(client.receipt(resent), Outcome::Accepted);

    assert_eq!(
        client.session.receive_roster_channel_text(after_reconnect),
        Err(ChannelTextError::Chat(ControlError::Stale.into()))
    );
    let before_reuse = client.notice(old_slot, 2, SLOT_NOTICE);
    let new_slot = client.install_roster(2, REPLACEMENT_ROW);
    assert_eq!(
        client.session.receive_roster_channel_text(before_reuse),
        Err(ChannelTextError::UnmappedSender)
    );
    assert!(client.view().messages.is_empty());
    client.authorize(3, REPLACEMENT);
    client
        .session
        .receive_roster_channel_text(client.notice(new_slot, 4, SLOT_NOTICE))
        .unwrap();
    let view = client.view();
    assert_eq!(view.messages.len(), 1);
    let message = &view.messages[0];
    assert_eq!(message.context, fresh.context);
    assert_eq!(
        (message.sequence, message.sender, message.echo),
        (id(4), REPLACEMENT, None)
    );
    assert_eq!(wire.writes.borrow().len(), 2);
}
