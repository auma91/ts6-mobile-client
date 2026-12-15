#![cfg(feature = "fixtures")]

use std::num::NonZeroU64;
use ts6_session::control::{
    self, Capability, Command, Context, Control, DenialReason, Evidence, Intent, Permissions, Room,
    Update as ControlUpdate,
};
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use ts6_session::roster::{
    DisplayName, Error, Member, MemberId, Roster, Snapshot, Stamp, TalkPower, Update, MAX_MEMBERS,
    MAX_NAME_BYTES,
};

type Client = Control<MockTransport, MockAudio, FakeClock>;

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn member_id(value: u64) -> MemberId {
    MemberId(id(value))
}

fn room(value: u64, parent: Option<u64>) -> Room {
    Room {
        id: id(value),
        parent: parent.map(id),
        locked: parent.is_some(),
        visible: None,
    }
}

fn member(value: u64, channel: u64) -> Member {
    Member {
        id: member_id(value),
        channel: id(channel),
        name: DisplayName::new("Sample participant 🎧").unwrap(),
        talk_power: TalkPower::Unknown,
    }
}

struct Fixture {
    client: Client,
    roster: Roster,
    key: MockKey,
}

impl Fixture {
    fn new() -> Self {
        let candidate = Context::new(id(1), id(2), id(3));
        let key = MockKey {
            server: candidate.server,
            identity: candidate.identity,
            locked: false,
        };
        let client = Control::ready(
            candidate,
            id(10),
            &key,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        let roster = Roster::new(&client);
        Self {
            client,
            roster,
            key,
        }
    }

    fn ready() -> Self {
        let mut fixture = Self::new();
        fixture
            .tree(1, &[room(10, None), room(20, Some(10)), room(30, None)])
            .unwrap();
        fixture.replace(1, &[member(1, 10)]).unwrap();
        fixture
    }

    fn stamp(&self, sequence: u64) -> Stamp {
        Stamp {
            cursor: self.client.snapshot().cursor(),
            sequence: id(sequence),
        }
    }

    fn tree(&mut self, sequence: u64, rooms: &[Room]) -> Result<(), control::Error> {
        self.client
            .replace_tree(self.client.snapshot().context, sequence, rooms)
    }

    fn control(&mut self, sequence: u64, update: ControlUpdate) {
        self.client
            .update(self.client.snapshot().context, sequence, update)
            .unwrap();
    }

    fn replace(&mut self, sequence: u64, members: &[Member]) -> Result<(), Error> {
        let stamp = self.stamp(sequence);
        self.roster
            .replace(&self.client, stamp, member_id(1), members)
    }

    fn apply(&mut self, sequence: u64, update: Update) -> Result<(), Error> {
        let stamp = self.stamp(sequence);
        self.roster.apply(&self.client, stamp, update)
    }

    fn snapshot(&mut self) -> Snapshot<'_> {
        self.roster.snapshot(&self.client).unwrap()
    }

    fn row(&mut self, value: u64) -> Member {
        self.snapshot().membership.unwrap().members[&member_id(value)].clone()
    }
}

#[test]
fn hierarchy_uses_control_order_and_hides_incoherent_membership() {
    let mut f = Fixture::new();
    assert!(f.snapshot().rooms.is_none());
    assert_eq!(f.replace(1, &[member(1, 10)]), Err(Error::Resync));

    let rooms = [room(10, None), room(30, Some(10)), room(20, Some(30))];
    f.tree(1, &rooms).unwrap();
    f.replace(2, &[member(1, 10), member(2, 20)]).unwrap();
    assert_eq!(f.snapshot().rooms, Some(rooms.as_slice()));

    for (sequence, invalid) in [
        (2, [room(10, None), room(20, Some(99))]),
        (3, [room(10, Some(20)), room(20, Some(10))]),
        (4, [room(10, None), room(10, None)]),
    ] {
        assert_eq!(f.tree(sequence, &invalid), Err(control::Error::InvalidTree));
        assert_eq!(f.snapshot().rooms, Some(rooms.as_slice()));
        assert_eq!(f.row(2).channel, id(20));
    }

    f.tree(5, &rooms[..2]).unwrap();
    assert_eq!(f.snapshot().rooms, Some(&rooms[..2]));
    assert!(f.snapshot().membership.is_none());
    assert_eq!(
        f.replace(3, &[member(1, 10), member(2, 20)]),
        Err(Error::InvalidMember)
    );
    f.replace(4, &[member(1, 10)]).unwrap();
    assert_eq!(f.snapshot().membership.unwrap().members.len(), 1);

    // Control can receive a tree that omits its still-confirmed placement.
    f.tree(6, &[room(30, None)]).unwrap();
    let view = f.snapshot();
    assert_eq!(view.channel, id(10));
    assert!(view.rooms.is_none() && view.membership.is_none());
}

#[test]
fn server_membership_and_talk_status_keep_stable_ids_and_room_scope() {
    let mut f = Fixture::ready();
    let joined = member(2, 20);
    f.apply(2, Update::Joined(joined.clone())).unwrap();
    for (sequence, state) in [
        (3, TalkPower::Requested),
        (4, TalkPower::Granted),
        (5, TalkPower::Revoked),
    ] {
        f.apply(
            sequence,
            Update::TalkPower {
                member: joined.id,
                channel: id(20),
                state,
            },
        )
        .unwrap();
        assert_eq!(f.row(2).talk_power, state);
    }

    f.apply(
        6,
        Update::Moved {
            member: joined.id,
            from: id(20),
            to: id(30),
        },
    )
    .unwrap();
    assert_eq!(f.row(2), member(2, 30));
    f.apply(
        7,
        Update::Left {
            member: joined.id,
            channel: id(30),
        },
    )
    .unwrap();
    assert!(!f
        .snapshot()
        .membership
        .unwrap()
        .members
        .contains_key(&joined.id));
    f.apply(8, Update::Joined(joined.clone())).unwrap();
    assert_eq!(f.row(2), joined);
    assert_eq!(
        f.apply(
            9,
            Update::TalkPower {
                member: joined.id,
                channel: id(30),
                state: TalkPower::Granted
            }
        ),
        Err(Error::InvalidMember)
    );
    assert!(f.snapshot().membership.is_none());
}

#[test]
fn local_movement_and_talk_capability_follow_control() {
    let mut f = Fixture::ready();
    let move_local = Update::Moved {
        member: member_id(1),
        from: id(10),
        to: id(20),
    };
    assert_eq!(f.apply(2, move_local.clone()), Err(Error::InvalidMember));
    assert_eq!(f.snapshot().channel, id(10));
    f.replace(3, &[member(1, 10)]).unwrap();

    let talk = |state| Update::TalkPower {
        member: member_id(1),
        channel: id(10),
        state,
    };
    f.apply(4, talk(TalkPower::Requested)).unwrap();
    f.apply(5, talk(TalkPower::Granted)).unwrap();
    assert_eq!(f.row(1).talk_power, TalkPower::Granted);
    assert_eq!(f.snapshot().talk, Capability::Unknown);

    let available = Capability::Available(Evidence::ServerPermissions);
    let denied = Capability::Denied(
        DenialReason::InsufficientTalkPower,
        Evidence::ServerPermissions,
    );
    for (sequence, capability) in [(2, available), (3, denied)] {
        f.control(
            sequence,
            ControlUpdate::Permissions(
                id(10),
                Permissions {
                    talk: capability,
                    ..Permissions::default()
                },
            ),
        );
        assert_eq!(f.snapshot().talk, capability);
    }
    f.apply(6, talk(TalkPower::Revoked)).unwrap();
    assert_eq!(f.row(1).talk_power, TalkPower::Revoked);

    f.client
        .submit(Command {
            schema: control::SCHEMA,
            context: f.client.snapshot().context,
            id: id(1),
            intent: Intent::Move(id(20)),
        })
        .unwrap();
    f.control(4, ControlUpdate::Ack(id(1), true));
    assert_eq!(f.row(1).channel, id(10));
    f.control(5, ControlUpdate::Placement(id(20)));
    assert_eq!(f.snapshot().channel, id(20));
    assert_eq!(f.snapshot().talk, Capability::Unknown);
    assert!(f.snapshot().membership.is_none());
    f.apply(7, move_local).unwrap();
    assert_eq!(f.row(1), member(1, 20));

    // A forced round trip cannot revive the previous room's member state.
    f.control(6, ControlUpdate::Placement(id(30)));
    f.control(7, ControlUpdate::Placement(id(20)));
    assert!(f.snapshot().membership.is_none());
    f.replace(8, &[member(1, 20)]).unwrap();
    assert_eq!(f.row(1).talk_power, TalkPower::Unknown);
}

#[test]
fn ordering_and_instance_checks_precede_mutation_and_loss_needs_a_fresh_roster() {
    let mut f = Fixture::ready();
    let first = f.stamp(1);
    let delayed = f.stamp(2);
    let mut replacement = Fixture::ready();
    let join = Update::Joined(member(2, 20));
    assert_eq!(
        f.roster.apply(&f.client, first, join.clone()),
        Err(Error::Duplicate)
    );
    assert_eq!(
        replacement
            .roster
            .apply(&replacement.client, delayed, join.clone()),
        Err(Error::Stale)
    );
    assert_eq!(
        f.roster
            .apply(&replacement.client, replacement.stamp(2), join.clone()),
        Err(Error::Stale)
    );
    assert_eq!(replacement.snapshot().membership.unwrap().sequence, 1);

    f.client.interrupt();
    assert_eq!(
        f.roster.apply(&f.client, delayed, join.clone()),
        Err(Error::Stale)
    );
    assert_eq!(f.snapshot().membership.unwrap().sequence, 1);
    assert_eq!(f.apply(3, join.clone()), Err(Error::Resync));
    assert!(f.snapshot().membership.is_none());
    assert_eq!(f.apply(2, join.clone()), Err(Error::Duplicate));
    assert_eq!(f.replace(3, &[member(1, 10)]), Err(Error::Duplicate));
    f.replace(4, &[member(1, 10)]).unwrap();
    assert_eq!(f.snapshot().membership.unwrap().sequence, 4);

    let previous = f.client.snapshot().context;
    let late = f.stamp(5);
    f.control(2, ControlUpdate::Lost);
    assert!(matches!(f.roster.snapshot(&f.client), Err(Error::NotReady)));
    assert_eq!(
        f.roster.apply(&f.client, late, join.clone()),
        Err(Error::NotReady)
    );
    f.client
        .reconnect(
            Context::new(previous.server, previous.identity, id(4)),
            id(10),
            &f.key,
        )
        .unwrap();
    f.tree(1, &[room(10, None), room(20, None)]).unwrap();
    assert!(matches!(f.roster.snapshot(&f.client), Err(Error::Stale)));
    f.roster = Roster::new(&f.client);
    assert_eq!(f.roster.apply(&f.client, late, join), Err(Error::Stale));
    f.replace(1, &[member(1, 10)]).unwrap();
    f.client.close();
    assert!(matches!(f.roster.snapshot(&f.client), Err(Error::Closed)));
}

#[test]
fn validates_baselines_and_bounds_names_and_members() {
    let mut f = Fixture::ready();
    for (sequence, members) in [
        (2, vec![member(1, 20)]),
        (3, vec![member(1, 10), member(1, 20)]),
        (4, vec![member(2, 10)]),
        (5, vec![member(1, 10), member(2, 99)]),
    ] {
        assert_eq!(f.replace(sequence, &members), Err(Error::InvalidMember));
        assert!(f.snapshot().membership.is_none());
    }

    let max = MAX_MEMBERS as u64;
    let mut members: Vec<_> = (1..=max).map(|n| member(n, 10)).collect();
    f.replace(6, &members).unwrap();
    assert_eq!(f.snapshot().membership.unwrap().members.len(), MAX_MEMBERS);
    assert_eq!(
        f.apply(7, Update::Joined(member(max + 1, 10))),
        Err(Error::Capacity)
    );
    members.push(member(max + 1, 10));
    assert_eq!(f.replace(8, &members), Err(Error::Capacity));
    assert!(f.snapshot().membership.is_none());

    let max_name = "é".repeat(MAX_NAME_BYTES / 2);
    assert_eq!(DisplayName::new(&max_name).unwrap().as_str(), max_name);
    for invalid in ["", " \u{2003}", "bad\nname", "nul\0name", &(max_name + "x")] {
        assert_eq!(DisplayName::new(invalid), Err(Error::InvalidName));
    }
    f.replace(9, &[member(1, 10)]).unwrap();
    let debug = format!("{:?} {:?}", f.snapshot(), Update::Joined(member(2, 10)));
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("Sample participant"));
}

#[test]
fn lost_control_history_requires_membership_resync() {
    let mut f = Fixture::ready();
    for _ in 0..=control::HISTORY {
        f.client.interrupt();
        assert!(f.snapshot().membership.is_some());
    }
    for _ in 0..=control::HISTORY {
        f.client.interrupt();
    }
    assert!(f.snapshot().membership.is_none());
    assert_eq!(
        f.apply(2, Update::Joined(member(2, 10))),
        Err(Error::Resync)
    );
    f.replace(3, &[member(1, 10), member(2, 10)]).unwrap();
    assert_eq!(f.snapshot().membership.unwrap().members.len(), 2);
}
