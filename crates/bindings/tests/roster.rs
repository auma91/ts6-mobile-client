use std::cell::{Cell, RefCell};
use std::future::Future;
use std::net::SocketAddr;
use std::num::NonZeroU64 as Id;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use ts6_bindings::chat::{Error as ChatError, Payloads};
use ts6_bindings::roster::{DisplayName, Error, Member, MemberId, Stamp, TalkPower, Update};
use ts6_bindings::{
    Context, Cursor, Error as ControlError, Room, Session, Update as ControlUpdate,
};
use ts6_session::control::{Capability, Control, Evidence, Permissions, Target};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use ts6_session::ports::KeyPort;
use ts6_session::transport::{
    Attempt, AuthenticatedPeer, Authentication, Backend, Driver, Event, Failure, FailureOrigin,
    Frame, Incoming, KeyRequest, PeerFingerprint, SetupToken, VerifiedPeer,
};

const SAMPLE_NAME: &str = "Synthetic participant";
const ROOMS: [Room; 2] = [
    Room {
        id: id(10),
        parent: None,
        locked: false,
        visible: Some(2),
    },
    Room {
        id: id(20),
        parent: Some(id(10)),
        locked: true,
        visible: None,
    },
];

const fn id(value: u64) -> Id {
    Id::new(value).unwrap()
}

fn candidate(epoch: u64) -> Context {
    Context::new(id(1), id(2), id(epoch))
}

fn keys() -> MockKey {
    MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    }
}

fn open() -> Session<MockTransport, MockAudio, FakeClock> {
    Session::open(
        Control::ready(
            candidate(1),
            id(10),
            &keys(),
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap(),
    )
}

fn member(value: u64, channel: u64) -> Member {
    Member {
        id: MemberId(id(value)),
        channel: id(channel),
        name: DisplayName::new(SAMPLE_NAME).unwrap(),
        talk_power: TalkPower::Unknown,
    }
}

fn stamp(cursor: Cursor, sequence: u64) -> Stamp {
    Stamp {
        cursor,
        sequence: id(sequence),
    }
}

#[derive(Default)]
struct Wakes(AtomicUsize);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(feature = "native-audio")]
#[test]
fn muted_owner_reads_room_scope_without_enabling_capture() {
    use std::num::NonZeroU16;
    use ts6_audio::wire::{self, LocalSlot};

    let session = open();
    let context = session.snapshot().context;
    session.replace_tree(context, 1, &ROOMS).unwrap();
    let cursor = session.snapshot().cursor();
    let local = LocalSlot {
        context,
        slot: NonZeroU16::new(7).unwrap(),
        member: MemberId(id(7)),
    };
    assert_eq!(
        session.room_scope(local),
        Err(wire::Error::MembershipUnavailable)
    );
    session
        .replace_roster(stamp(cursor, 1), local.member, &[member(7, 10)])
        .unwrap();
    let first = session.room_scope(local).unwrap();
    // A repeated server, identity, epoch, roster and cursor still belong to a
    // separately admitted control instance. Its callbacks cannot be substituted.
    let second = open();
    let other_context = second.snapshot().context;
    second.replace_tree(other_context, 1, &ROOMS).unwrap();
    second
        .replace_roster(
            stamp(second.snapshot().cursor(), 1),
            local.member,
            &[member(7, 10)],
        )
        .unwrap();
    assert_eq!(second.room_scope(local), Err(wire::Error::StaleScope));
    let other_local = LocalSlot {
        context: other_context,
        ..local
    };
    assert_ne!(second.room_scope(other_local).unwrap(), first);
    session
        .replace_roster(
            stamp(cursor, 2),
            local.member,
            &[member(7, 10), member(8, 10)],
        )
        .unwrap();
    assert_ne!(session.room_scope(local).unwrap(), first);
    let other = LocalSlot {
        member: MemberId(id(8)),
        ..local
    };
    assert_eq!(session.room_scope(other), Err(wire::Error::LocalIdentity));
    let view = session.snapshot().view;
    assert!(!view.microphone_open && !view.mic_allowed);
}

#[test]
fn owned_roster_reads_keep_control_batches_and_chat_authority_independent() {
    let session = open();
    let initial = session.snapshot();
    let empty = session.roster_snapshot(initial.cursor()).unwrap();
    assert_eq!(empty.channel, id(10));
    assert_eq!(empty.talk, Capability::Unknown);
    assert!(empty.rooms.is_none() && empty.membership.is_none());

    session.replace_tree(initial.context, 1, &ROOMS).unwrap();
    let talk = Capability::Available(Evidence::Synthetic);
    session
        .update(
            initial.context,
            2,
            ControlUpdate::Permissions(
                id(10),
                Permissions {
                    talk,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    let cursor = session.snapshot().cursor();
    let without_members = session.roster_snapshot(cursor).unwrap();
    assert_eq!(without_members.rooms.as_deref(), Some(ROOMS.as_slice()));
    assert!(without_members.membership.is_none());
    session.enable_chat(Payloads::default()).unwrap();
    let scope = session.chat_view(cursor).unwrap().scope;
    let mut subscriber = session.subscribe().unwrap();
    let mut wait = pin!(subscriber.next_batch(cursor, 1));
    let wakes = Arc::new(Wakes::default());
    let waker = Waker::from(wakes.clone());
    let mut cx = TaskContext::from_waker(&waker);
    assert!(wait.as_mut().poll(&mut cx).is_pending());

    let local = member(7, 10);
    let peer = member(8, 20);
    session
        .replace_roster(stamp(cursor, 1), local.id, &[peer.clone(), local.clone()])
        .unwrap();
    let before = session.roster_snapshot(cursor).unwrap();
    assert_eq!(before.cursor, cursor);
    assert_eq!(before.talk, talk);
    let membership = before.membership.as_ref().unwrap();
    assert_eq!(membership.sequence, 1);
    assert_eq!(membership.local, local.id);
    assert_eq!(membership.members, [local, peer.clone()]);
    assert_eq!(membership.members[1].name.as_str(), SAMPLE_NAME);
    assert!(!format!("{before:?}").contains(SAMPLE_NAME));
    let draft = session
        .draft_chat(scope, Target::Peer(peer.id.0), "synthetic text")
        .unwrap();
    assert_eq!(
        session.send_chat(draft, id(1)),
        Err(ChatError::Control(ControlError::Unverified))
    );

    session
        .apply_roster(
            stamp(cursor, 2),
            Update::TalkPower {
                member: peer.id,
                channel: peer.channel,
                state: TalkPower::Granted,
            },
        )
        .unwrap();
    let after = session.roster_snapshot(cursor).unwrap().membership.unwrap();
    assert_eq!(after.sequence, 2);
    assert_eq!(after.members[1].talk_power, TalkPower::Granted);
    assert_eq!(membership.members[1].talk_power, TalkPower::Unknown);
    assert_eq!(session.snapshot().cursor(), cursor);
    assert_eq!(wakes.0.load(Ordering::Relaxed), 0);
    assert!(wait.as_mut().poll(&mut cx).is_pending());
}

#[test]
fn control_moves_and_tree_changes_withhold_membership_until_reconciled() {
    let session = open();
    let context = session.snapshot().context;
    session.replace_tree(context, 1, &ROOMS).unwrap();
    let old = session.snapshot().cursor();
    let local = member(7, 10);
    session
        .replace_roster(stamp(old, 1), local.id, std::slice::from_ref(&local))
        .unwrap();

    session
        .update(context, 2, ControlUpdate::Placement(id(20)))
        .unwrap();
    let current = session.snapshot().cursor();
    assert_eq!(session.roster_snapshot(old).unwrap_err(), Error::Stale);
    let view = session.roster_snapshot(current).unwrap();
    assert_eq!(view.channel, id(20));
    assert!(view.membership.is_none());
    session
        .apply_roster(
            stamp(current, 2),
            Update::Moved {
                member: local.id,
                from: id(10),
                to: id(20),
            },
        )
        .unwrap();
    assert_eq!(
        session
            .roster_snapshot(current)
            .unwrap()
            .membership
            .unwrap()
            .members,
        [member(7, 20)]
    );

    session.replace_tree(context, 3, &ROOMS[..1]).unwrap();
    let view = session
        .roster_snapshot(session.snapshot().cursor())
        .unwrap();
    assert_eq!(view.channel, id(20));
    assert!(view.rooms.is_none() && view.membership.is_none());
}

#[test]
fn rejected_observations_require_a_newer_baseline() {
    let session = open();
    let context = session.snapshot().context;
    session.replace_tree(context, 1, &ROOMS).unwrap();
    let cursor = session.snapshot().cursor();
    let local = member(7, 10);
    let baseline = [local.clone()];
    let peer = member(8, 10);
    session
        .replace_roster(stamp(cursor, 1), local.id, &baseline)
        .unwrap();

    let foreign = open().snapshot().cursor();
    assert_eq!(foreign.context.epoch, cursor.context.epoch);
    assert_eq!(session.roster_snapshot(foreign).unwrap_err(), Error::Stale);
    assert_eq!(
        session.replace_roster(stamp(foreign, 99), local.id, &baseline),
        Err(Error::Stale)
    );
    assert_eq!(
        session
            .roster_snapshot(cursor)
            .unwrap()
            .membership
            .unwrap()
            .sequence,
        1
    );

    assert_eq!(
        session.apply_roster(stamp(cursor, 3), Update::Joined(peer.clone())),
        Err(Error::Resync)
    );
    assert!(session
        .roster_snapshot(cursor)
        .unwrap()
        .membership
        .is_none());
    assert_eq!(
        session.replace_roster(stamp(cursor, 3), local.id, &baseline),
        Err(Error::Duplicate)
    );
    session
        .replace_roster(stamp(cursor, 4), local.id, &baseline)
        .unwrap();
    assert_eq!(
        session.replace_roster(
            stamp(cursor, 5),
            local.id,
            &[local.clone(), peer.clone(), member(9, 10)]
        ),
        Err(Error::InvalidMember)
    );
    assert!(session
        .roster_snapshot(cursor)
        .unwrap()
        .membership
        .is_none());
    session
        .replace_roster(stamp(cursor, 6), local.id, &baseline)
        .unwrap();
    assert_eq!(
        session.apply_roster(
            stamp(cursor, 7),
            Update::Left {
                member: local.id,
                channel: local.channel
            }
        ),
        Err(Error::InvalidMember)
    );
    assert!(session
        .roster_snapshot(cursor)
        .unwrap()
        .membership
        .is_none());
    session
        .replace_roster(stamp(cursor, 8), local.id, &baseline)
        .unwrap();

    session
        .update(
            context,
            2,
            ControlUpdate::Permissions(
                id(10),
                Permissions {
                    talk: Capability::Available(Evidence::Synthetic),
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    let current = session.snapshot().cursor();
    assert_eq!(
        session.apply_roster(stamp(cursor, 9), Update::Joined(peer)),
        Err(Error::Stale)
    );
    assert!(session
        .roster_snapshot(current)
        .unwrap()
        .membership
        .is_none());
    assert_eq!(
        session.replace_roster(stamp(current, 9), local.id, &baseline),
        Err(Error::Duplicate)
    );
    session
        .replace_roster(stamp(current, 10), local.id, &baseline)
        .unwrap();
    assert!(session
        .roster_snapshot(current)
        .unwrap()
        .membership
        .is_some());
}

#[test]
fn oversized_membership_is_rejected_and_exact_capacity_is_owned() {
    use ts6_bindings::roster::MAX_MEMBERS;

    let session = open();
    let initial = session.snapshot();
    let mut rooms = ROOMS.to_vec();
    rooms.extend((21..).take(4096 - ROOMS.len()).map(|channel| Room {
        id: id(channel),
        ..ROOMS[1]
    }));
    session.replace_tree(initial.context, 1, &rooms).unwrap();
    let cursor = session.snapshot().cursor();
    let mut members: Vec<_> = (1..=MAX_MEMBERS as u64).map(|n| member(n, 20)).collect();
    members[0].channel = id(10);
    let local = members[0].id;
    session
        .replace_roster(stamp(cursor, 1), local, &members)
        .unwrap();
    let view = session.roster_snapshot(cursor).unwrap();
    assert_eq!(view.rooms.unwrap(), rooms);
    assert_eq!(view.membership.unwrap().members.len(), MAX_MEMBERS);
    members.push(member(MAX_MEMBERS as u64 + 1, 20));
    assert_eq!(
        session.replace_roster(stamp(cursor, 2), local, &members),
        Err(Error::Capacity)
    );
    assert!(session
        .roster_snapshot(cursor)
        .unwrap()
        .membership
        .is_none());
}

#[test]
fn loss_direct_reconnect_and_close_retire_the_roster_feed() {
    let session = open();
    let context = session.snapshot().context;
    session.replace_tree(context, 1, &ROOMS).unwrap();
    let old = session.snapshot().cursor();
    let local = member(7, 10);
    let baseline = [local.clone()];
    session
        .replace_roster(stamp(old, 9), local.id, &baseline)
        .unwrap();
    session.update(context, 2, ControlUpdate::Lost).unwrap();
    let lost = session.snapshot().cursor();
    assert_eq!(session.roster_snapshot(lost).unwrap_err(), Error::NotReady);
    assert_eq!(
        session.replace_roster(stamp(lost, 1), local.id, &baseline),
        Err(Error::NotReady)
    );

    session.reconnect(candidate(2), id(10), &keys()).unwrap();
    let fresh = session.snapshot().cursor();
    assert_eq!(session.roster_snapshot(old).unwrap_err(), Error::Stale);
    let view = session.roster_snapshot(fresh).unwrap();
    assert!(view.rooms.is_none() && view.membership.is_none());
    session.replace_tree(fresh.context, 1, &ROOMS).unwrap();
    let fresh = session.snapshot().cursor();
    let joined = Update::Joined(member(8, 20));
    assert_eq!(
        session.apply_roster(stamp(fresh, 1), joined.clone()),
        Err(Error::Resync)
    );
    session
        .replace_roster(stamp(fresh, 2), local.id, &baseline)
        .unwrap();
    assert_eq!(
        session.replace_roster(stamp(old, 99), local.id, &baseline),
        Err(Error::Stale)
    );
    assert_eq!(
        session.apply_roster(stamp(old, 100), joined.clone()),
        Err(Error::Stale)
    );
    assert_eq!(
        session
            .roster_snapshot(fresh)
            .unwrap()
            .membership
            .unwrap()
            .sequence,
        2
    );

    let closed = pin!(session.close()).poll(&mut TaskContext::from_waker(Waker::noop()));
    assert!(closed.is_ready());
    let cursor = session.snapshot().cursor();
    assert_eq!(session.roster_snapshot(cursor).unwrap_err(), Error::Closed);
    assert_eq!(
        session.replace_roster(stamp(cursor, 3), local.id, &baseline),
        Err(Error::Closed)
    );
    assert_eq!(
        session.apply_roster(stamp(cursor, 3), joined),
        Err(Error::Closed)
    );
}

#[derive(Default)]
struct Wire(Cell<Option<Frame>>);

const ENDPOINT: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(
    std::net::Ipv4Addr::new(192, 0, 2, 1),
    9987,
));

impl Backend for &Wire {
    type Resolution = Attempt;
    type Connection = Id;
    type Request = ();

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(
        &mut self,
        attempt: &mut Attempt,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*attempt, ENDPOINT)))
    }

    fn acquire(&mut self, epoch: Id, _: SocketAddr) -> Result<Id, Failure> {
        Ok(epoch)
    }

    fn poll_peer(&mut self, epoch: &mut Id) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            server: id(1),
            epoch: *epoch,
            endpoint: ENDPOINT,
            fingerprint: PeerFingerprint::new([1; 32]),
        }))
    }

    fn authenticate(&mut self, _: &mut Id, _: &Authentication) -> Result<(), Failure> {
        Ok(())
    }

    fn bind_context(&mut self, _: &mut Id, _: Context) {}

    fn poll_frame(&mut self, _: &mut Id) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        self.0
            .take()
            .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }

    fn send(&mut self, _: &mut Id, _: ts6_bindings::Command) -> Result<(), ControlError> {
        unreachable!("roster does not send commands")
    }

    fn quit(&mut self, _: &mut Id, _: u64) -> Result<(), Failure> {
        Ok(())
    }

    fn poll_quit(&mut self, _: &mut Id) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

struct DriverKeys(VerifiedPeer);

impl KeyPort for DriverKeys {
    fn unlock(&self, _: Id, _: Id) -> Result<Id, ControlError> {
        Err(ControlError::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        self.0.matches(token).then_some(()).ok_or(Failure::Stale)
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<Id, ControlError> {
        if !request.matches(&self.0) {
            return Err(ControlError::Stale);
        }
        keys().unlock_for_attempt(request.context())
    }
}

fn synchronize(driver: &mut Driver<&Wire, FakeClock>, wire: &Wire, context: Context) -> DriverKeys {
    driver.start(context, None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(context, ENDPOINT).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    let keys = DriverKeys(driver.take_verified_peer(context).unwrap());
    driver.authenticate(context, &keys).unwrap();
    wire.0.set(Some(Frame {
        context,
        sequence: 1,
        incoming: Incoming::Admitted,
    }));
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    wire.0.set(Some(Frame {
        context,
        sequence: 2,
        incoming: Incoming::Synchronized(id(10)),
    }));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(_)))));
    keys
}

#[test]
fn driver_reconnect_requires_a_fresh_roster_baseline() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let first = candidate(1);
    let keys = synchronize(&mut port.borrow_mut(), &wire, first);
    let session = Session::open_driver(
        &port,
        first,
        &keys,
        MockAudio::default(),
        FakeClock::default(),
    )
    .unwrap();
    let context = session.snapshot().context;
    session.replace_tree(context, 3, &ROOMS).unwrap();
    let old = session.snapshot().cursor();
    let local = member(7, 10);
    let baseline = [local.clone()];
    session
        .replace_roster(stamp(old, 9), local.id, &baseline)
        .unwrap();

    wire.0.set(Some(Frame {
        context,
        sequence: 4,
        incoming: Incoming::Update(ControlUpdate::Lost),
    }));
    let Some((scope, Event::Update(sequence, update))) = port.borrow_mut().poll() else {
        panic!("expected loss");
    };
    session.update(scope, sequence, update).unwrap();
    assert_eq!(
        session
            .roster_snapshot(session.snapshot().cursor())
            .unwrap_err(),
        Error::NotReady
    );
    assert!(port.borrow_mut().poll().is_none());
    let next = candidate(2);
    let keys = synchronize(&mut port.borrow_mut(), &wire, next);
    session.reconnect_driver(&port, next, &keys).unwrap();
    let fresh = session.snapshot().cursor();
    assert!(session.roster_snapshot(fresh).unwrap().membership.is_none());
    session.replace_tree(fresh.context, 3, &ROOMS).unwrap();
    let fresh = session.snapshot().cursor();
    assert_eq!(
        session.replace_roster(stamp(old, 10), local.id, &baseline),
        Err(Error::Stale)
    );
    session
        .replace_roster(stamp(fresh, 1), local.id, &baseline)
        .unwrap();
    assert_eq!(
        session
            .roster_snapshot(fresh)
            .unwrap()
            .membership
            .unwrap()
            .sequence,
        1
    );
}
