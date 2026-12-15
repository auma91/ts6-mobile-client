use super::{
    EnterViewBatch, EnterViewCommand, Error, MAX_BATCH_BYTES, MAX_COMMAND_BYTES, MAX_FIELDS,
};
use crate::control::{Context, Control, Room, Update};
use crate::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use crate::roster::{self, MemberId, Roster, Stamp, TalkPower, MAX_MEMBERS, MAX_NAME_BYTES};
use std::num::{NonZeroU16, NonZeroU64};

const LOCAL: &str =
    "notifycliententerview clid=7 ctid=10 client_nickname=Local client_type=0 client_unique_identifier=local=";
const PEER: &str = "ctid=20 clid=8 client_type=0 client_nickname=\u{c9}cho\\s\\p\\s\\/\\\\s client_unique_identifier=peer\\/= client_database_id=42 reasonid=0";
const QUERY: &str = "clid=9 ctid=0 client_nickname=Query client_type=1";

type Client = Control<MockTransport, MockAudio, FakeClock>;

fn entry(rows: &str) -> String {
    format!("notifycliententerview {rows}")
}

fn command(stamp: Stamp, payload: &str) -> EnterViewCommand<'_> {
    EnterViewCommand {
        stamp,
        payload: payload.as_bytes(),
    }
}

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn lookup(uid: &str) -> Option<MemberId> {
    match uid {
        "local=" => Some(MemberId(id(101))),
        "peer/=" | "collision=" => Some(MemberId(id(102))),
        "other=" => Some(MemberId(id(103))),
        _ => None,
    }
}

struct Fixture {
    control: Client,
    roster: Roster,
}

impl Fixture {
    fn new() -> Self {
        let candidate = Context::new(id(1), id(2), id(3));
        let key = MockKey {
            server: candidate.server,
            identity: candidate.identity,
            locked: false,
        };
        let mut control = Control::ready(
            candidate,
            id(10),
            &key,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        control
            .replace_tree(
                control.snapshot().context,
                1,
                &[
                    Room {
                        id: id(10),
                        parent: None,
                        locked: false,
                        visible: Some(1),
                    },
                    Room {
                        id: id(20),
                        parent: Some(id(10)),
                        locked: false,
                        visible: Some(1),
                    },
                ],
            )
            .unwrap();
        let roster = Roster::new(&control);
        Self { control, roster }
    }

    fn batch(&self, sequence: u64) -> EnterViewBatch {
        EnterViewBatch {
            stamp: Stamp {
                cursor: self.control.snapshot().cursor(),
                sequence: id(sequence),
            },
            local_slot: NonZeroU16::new(7).unwrap(),
            local_member: MemberId(id(101)),
        }
    }

    fn identity(&self, stamp: Stamp, slot: u16) -> Option<(MemberId, &str)> {
        let binding =
            self.roster
                .resolve_slot(&self.control, stamp, NonZeroU16::new(slot).unwrap())?;
        Some((binding.member.id, binding.server_uid()))
    }

    fn receive(&mut self, sequence: u64, payload: impl AsRef<[u8]>) -> Result<(), Error> {
        self.receive_batch(sequence, [payload.as_ref()])
    }

    fn receive_batch<'a>(
        &mut self,
        sequence: u64,
        payloads: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<(), Error> {
        let batch = self.batch(sequence);
        let stamp = batch.stamp;
        self.roster.replace_from_enter_view(
            &self.control,
            batch,
            payloads
                .into_iter()
                .map(|payload| EnterViewCommand { stamp, payload }),
            lookup,
        )
    }
}

#[test]
fn installs_full_commands_and_keeps_identity_when_slots_change() {
    let mut f = Fixture::new();
    let first = f.batch(1).stamp;
    let occupants = entry(&format!("{PEER}|{QUERY} client_unique_identifier=ignored="));
    f.receive_batch(1, [occupants.as_bytes(), LOCAL.as_bytes()])
        .unwrap();
    assert_eq!(f.identity(first, 7), Some((MemberId(id(101)), "local=")));
    assert_eq!(f.identity(first, 8), Some((MemberId(id(102)), "peer/=")));
    assert!(f.identity(first, 9).is_none());
    assert!(f.identity(first, 10).is_none());

    let view = f.roster.snapshot(&f.control).unwrap().membership.unwrap();
    assert_eq!(view.sequence, 1);
    assert_eq!(view.local, MemberId(id(101)));
    assert_eq!(view.members.len(), 2);
    let peer = &view.members[&MemberId(id(102))];
    assert_eq!(peer.channel, id(20));
    assert_eq!(peer.name.as_str(), "\u{c9}cho | /\\s");
    assert_eq!(peer.talk_power, TalkPower::Unknown);
    let debug = format!("{view:?}");
    for identifying_text in ["Local", "\u{c9}cho", "peer/=", "local="] {
        assert!(!debug.contains(identifying_text));
    }

    let peer_new_slot = PEER.replace("clid=8", "clid=5");
    let second = f.batch(2).stamp;
    f.receive(2, format!("{LOCAL}|{peer_new_slot}")).unwrap();
    assert!(f.identity(first, 5).is_none());
    assert!(f.identity(first, 8).is_none());
    assert!(f.identity(second, 8).is_none());
    assert_eq!(f.identity(second, 5), Some((MemberId(id(102)), "peer/=")));
    let view = f.roster.snapshot(&f.control).unwrap().membership.unwrap();
    assert!(view.members.contains_key(&MemberId(id(102))));
    let reused_slot = peer_new_slot.replace(r"peer\/=", "other=");
    f.receive(3, format!("{LOCAL}|{reused_slot}")).unwrap();
    assert!(f.identity(second, 5).is_none());
    assert_eq!(
        f.identity(f.batch(3).stamp, 5),
        Some((MemberId(id(103)), "other="))
    );
    let view = f.roster.snapshot(&f.control).unwrap().membership.unwrap();
    assert!(view.members.contains_key(&MemberId(id(103))));
    assert!(!view.members.contains_key(&MemberId(id(102))));
}

#[test]
fn resolves_only_the_original_stamp_without_borrowing_control() {
    let mut f = Fixture::new();
    let first = f.batch(1).stamp;
    f.receive(1, LOCAL).unwrap();
    let binding = f
        .roster
        .resolve_slot(&f.control, first, NonZeroU16::new(7).unwrap())
        .unwrap();
    f.control
        .update(first.cursor.context, 2, Update::MicPermission(true))
        .unwrap();
    assert_eq!(binding.server_uid(), "local=");
    let later = f.batch(1).stamp;
    assert_ne!(later.cursor, first.cursor);
    assert!(f.roster.snapshot(&f.control).unwrap().membership.is_some());
    assert!(f.identity(later, 7).is_none());
    assert!(f
        .identity(
            Stamp {
                sequence: id(2),
                ..first
            },
            7
        )
        .is_none());
    assert!(f.identity(Fixture::new().batch(1).stamp, 7).is_none());
    assert_eq!(f.identity(first, 7), Some((MemberId(id(101)), "local=")));
}

#[test]
fn deltas_and_manual_replace_cannot_rebind_an_old_slot() {
    let mut f = Fixture::new();
    let first = f.batch(1).stamp;
    f.receive(1, format!("{LOCAL}|{PEER}")).unwrap();
    let view = f.roster.snapshot(&f.control).unwrap().membership.unwrap();
    let local = view.members[&view.local].clone();
    let peer = view.members[&MemberId(id(102))].clone();

    f.roster
        .apply(
            &f.control,
            f.batch(2).stamp,
            roster::Update::Left {
                member: peer.id,
                channel: peer.channel,
            },
        )
        .unwrap();
    assert!(f.identity(first, 8).is_none());
    f.roster
        .apply(
            &f.control,
            f.batch(3).stamp,
            roster::Update::Joined(peer.clone()),
        )
        .unwrap();
    assert!(f.identity(first, 8).is_none());
    assert!(f.identity(f.batch(3).stamp, 8).is_none());

    f.receive(4, format!("{LOCAL}|{PEER}")).unwrap();
    let decoded = f.batch(4).stamp;
    assert!(f.identity(decoded, 8).is_some());
    let manual = f.batch(5).stamp;
    f.roster
        .replace(&f.control, manual, local.id, &[local, peer])
        .unwrap();
    assert!(f.roster.snapshot(&f.control).unwrap().membership.is_some());
    assert!(f.identity(decoded, 8).is_none());
    assert!(f.identity(manual, 8).is_none());
}

#[test]
fn control_room_round_trip_tree_change_and_history_gap_retire_slot_evidence() {
    let mut f = Fixture::new();
    let first = f.batch(1).stamp;
    f.receive(1, format!("{LOCAL}|{PEER}")).unwrap();
    let context = first.cursor.context;
    f.control
        .update(context, 2, Update::Placement(id(20)))
        .unwrap();
    assert!(f.identity(first, 8).is_none());
    f.control
        .update(context, 3, Update::Placement(id(10)))
        .unwrap();
    assert!(f.identity(first, 8).is_none());

    f.receive(2, LOCAL).unwrap();
    let second = f.batch(2).stamp;
    assert!(f.identity(second, 7).is_some());
    let rooms = f.control.tree(second.cursor).unwrap().to_vec();
    f.control.replace_tree(context, 4, &[]).unwrap();
    f.control.replace_tree(context, 5, &rooms).unwrap();
    assert!(f.identity(second, 7).is_none());

    f.receive(3, LOCAL).unwrap();
    let third = f.batch(3).stamp;
    for i in 0..=crate::control::HISTORY as u64 {
        f.control
            .update(context, i + 6, Update::MicPermission(i % 2 == 0))
            .unwrap();
    }
    assert!(f.identity(third, 7).is_none());
    assert!(f.roster.snapshot(&f.control).unwrap().membership.is_none());
}

#[test]
fn old_slot_evidence_cannot_cross_reconnect_admission() {
    let mut f = Fixture::new();
    let old = f.batch(1).stamp;
    f.receive(1, LOCAL).unwrap();
    let rooms = f.control.tree(old.cursor).unwrap().to_vec();
    let context = old.cursor.context;
    f.control.update(context, 2, Update::Lost).unwrap();
    assert!(f.identity(old, 7).is_none());

    let next = Context::new(context.server, context.identity, id(4));
    let key = MockKey {
        server: next.server,
        identity: next.identity,
        locked: false,
    };
    f.control.reconnect(next, id(10), &key).unwrap();
    f.control
        .replace_tree(f.control.snapshot().context, 1, &rooms)
        .unwrap();
    assert!(f.identity(old, 7).is_none());
    f.roster = Roster::new(&f.control);
    f.receive(1, LOCAL).unwrap();
    assert!(f.identity(old, 7).is_none());
    assert_eq!(
        f.identity(f.batch(1).stamp, 7),
        Some((MemberId(id(101)), "local="))
    );
}

#[test]
fn a_failed_install_or_delta_leaves_no_slot_evidence() {
    let mut f = Fixture::new();
    let first = f.batch(1).stamp;
    f.receive(1, format!("{LOCAL}|{PEER}")).unwrap();
    let rejected = f.batch(2).stamp;
    assert_eq!(
        f.receive(2, format!("{LOCAL}|{}", PEER.replace("ctid=20", "ctid=10"))),
        Err(Error::Roster(roster::Error::InvalidMember))
    );
    assert!(f.identity(first, 8).is_none());
    assert!(f.identity(rejected, 7).is_none());
    assert!(f.identity(rejected, 8).is_none());

    f.receive(3, format!("{LOCAL}|{PEER}")).unwrap();
    let third = f.batch(3).stamp;
    let delta = f.batch(4).stamp;
    assert_eq!(
        f.roster.apply(
            &f.control,
            delta,
            roster::Update::Left {
                member: MemberId(id(102)),
                channel: id(10),
            }
        ),
        Err(roster::Error::InvalidMember)
    );
    assert!(f.identity(third, 8).is_none());
    assert!(f.identity(delta, 8).is_none());
    assert!(f.roster.snapshot(&f.control).unwrap().membership.is_none());
}

#[test]
fn accepts_bare_optional_fields_as_empty_values() {
    let mut f = Fixture::new();
    let payload = format!(
        "{LOCAL} client_meta_data client_away_message= client_badges|{PEER} client_away_message client_meta_data= client_badges="
    );
    f.receive(1, payload).unwrap();
    let membership = f.roster.snapshot(&f.control).unwrap().membership.unwrap();
    assert_eq!(membership.members.len(), 2);
    assert_eq!(
        membership.members[&MemberId(id(101))].name.as_str(),
        "Local"
    );
    assert_eq!(
        membership.members[&MemberId(id(102))].name.as_str(),
        "\u{c9}cho | /\\s"
    );
}

#[test]
fn rejects_malformed_commands_without_partial_publication() {
    let mut f = Fixture::new();
    let mut malformed = vec![
        "".into(),
        format!("{LOCAL}|"),
        format!("{LOCAL}||{PEER}"),
        format!("{LOCAL} |{PEER}"),
        "notifycliententerview ".into(),
        "notifycliententerview".into(),
        format!("{LOCAL}\nnotifycliententerview {PEER}"),
        format!("{LOCAL} clid=7"),
        format!("{LOCAL} client_database_id=1 client_database_id=2"),
        format!("{LOCAL} client_badges client_badges="),
        format!("{LOCAL} client_badges=example client_badges"),
        format!("{LOCAL}  client_badges"),
        format!("{LOCAL} bad-key"),
        format!("{LOCAL} bad-key=1"),
        format!(r"{LOCAL} ignored=\q"),
        LOCAL.replace("clid=7", "clid=+7"),
        LOCAL.replace("clid=7", "clid=0"),
        LOCAL.replace("clid=7", "clid=65536"),
        LOCAL.replace("ctid=10", "ctid=18446744073709551616"),
        LOCAL.replace("ctid=10", "ctid=0"),
        LOCAL.replace("ctid=10", "cid=10"),
        LOCAL.replace("client_type=0", "client_type=2"),
        LOCAL.replace("Local", r"bad\q"),
        LOCAL.replace("Local", "bad\\"),
        LOCAL.replace("Local", r"bad\nname"),
        LOCAL.replace("Local", r"\s"),
        LOCAL.replace("local=", r"local\s="),
        format!("{LOCAL}|{}", PEER.replace("clid=8", "clid=07")),
        format!("{LOCAL}|{}", QUERY.replace("clid=9", "clid=7")),
    ];
    for (key, value) in [
        ("clid", "7"),
        ("ctid", "10"),
        ("client_nickname", "Local"),
        ("client_type", "0"),
        ("client_unique_identifier", "local="),
    ] {
        let required = format!(" {key}={value}");
        malformed.extend([
            LOCAL.replace(&required, ""),
            LOCAL.replace(&required, &format!(" {key}")),
            LOCAL.replace(&required, &format!(" {key}=")),
        ]);
    }
    for (index, body) in malformed.iter().enumerate() {
        let sequence = index as u64 * 2 + 1;
        f.receive(sequence, LOCAL).unwrap();
        assert_eq!(
            f.receive(sequence + 1, body),
            Err(Error::Malformed),
            "fixture {index}"
        );
        assert!(f.roster.snapshot(&f.control).unwrap().membership.is_none());
        assert_eq!(
            f.receive(sequence + 1, LOCAL),
            Err(Error::Roster(roster::Error::Duplicate))
        );
    }
    assert_eq!(f.receive(100, [0xff]), Err(Error::Malformed));
}

#[test]
fn rejects_missing_and_unrelated_commands_in_a_completed_batch() {
    let mut f = Fixture::new();
    f.receive(1, LOCAL).unwrap();
    for (sequence, wrong_command) in [
        (2, "notifyclientmoved ctid=20 clid=8"),
        (3, "channellistfinished"),
        (4, PEER),
    ] {
        assert_eq!(
            f.receive_batch(sequence, [LOCAL.as_bytes(), wrong_command.as_bytes()]),
            Err(Error::UnexpectedCommand)
        );
        assert!(f.roster.snapshot(&f.control).unwrap().membership.is_none());
    }
    let partial = entry("clid=8 ctid=20 client_nickname=Peer");
    assert_eq!(
        f.receive_batch(5, [LOCAL.as_bytes(), partial.as_bytes()]),
        Err(Error::Malformed)
    );
    assert_eq!(
        f.receive_batch(6, []),
        Err(Error::Roster(roster::Error::InvalidMember))
    );
}

#[test]
fn rejects_unmapped_or_conflicting_identities_across_commands() {
    let mut f = Fixture::new();
    let unmapped = entry(&PEER.replace(r"peer\/=", "unknown="));
    assert_eq!(
        f.receive_batch(1, [LOCAL.as_bytes(), unmapped.as_bytes()]),
        Err(Error::UnmappedIdentity)
    );
    assert_eq!(
        f.receive(2, LOCAL.replace("local=", "other=")),
        Err(Error::LocalIdentity)
    );
    assert_eq!(
        f.receive(3, LOCAL.replace("clid=7", "clid=8")),
        Err(Error::LocalIdentity)
    );

    // The room count allows both peers so only their identity can conflict.
    let mut rooms = f
        .control
        .tree(f.control.snapshot().cursor())
        .unwrap()
        .to_vec();
    rooms[1].visible = Some(2);
    f.control
        .replace_tree(f.control.snapshot().context, 2, &rooms)
        .unwrap();
    let peer = entry(PEER);
    let same_uid = peer
        .replace("clid=8", "clid=9")
        .replace(r"peer\/=", "peer/=");
    let collision = same_uid.replace("peer/=", "collision=");
    for (sequence, second_peer) in [(4, same_uid), (5, collision)] {
        assert_eq!(
            f.receive_batch(
                sequence,
                [LOCAL.as_bytes(), peer.as_bytes(), second_peer.as_bytes()]
            ),
            Err(Error::Roster(roster::Error::InvalidMember))
        );
    }
    let reused_slot = peer.replace(r"peer\/=", "other=");
    assert_eq!(
        f.receive_batch(
            6,
            [LOCAL.as_bytes(), peer.as_bytes(), reused_slot.as_bytes()]
        ),
        Err(Error::Malformed)
    );
    assert_eq!(
        f.receive(7, peer),
        Err(Error::Roster(roster::Error::InvalidMember))
    );
    assert_eq!(
        f.receive(8, entry(QUERY)),
        Err(Error::Roster(roster::Error::InvalidMember))
    );
}

#[test]
fn uses_existing_roster_checks_for_tree_placement_and_occupancy() {
    let mut f = Fixture::new();
    let wrong_room = LOCAL.replace("ctid=10", "ctid=20");
    let unknown_room = PEER.replace("ctid=20", "ctid=30");
    let over_count = PEER.replace("ctid=20", "ctid=10");
    for (sequence, body) in [
        (1, wrong_room),
        (2, format!("{LOCAL}|{unknown_room}")),
        (3, format!("{LOCAL}|{over_count}")),
    ] {
        assert_eq!(
            f.receive(sequence, body),
            Err(Error::Roster(roster::Error::InvalidMember))
        );
    }
    f.control
        .replace_tree(f.control.snapshot().context, 2, &[])
        .unwrap();
    assert_eq!(
        f.receive(4, LOCAL),
        Err(Error::Roster(roster::Error::Resync))
    );
}

#[test]
fn mixed_batch_consumes_sequence_and_invalidates_membership_before_lookup() {
    let mut f = Fixture::new();
    let peer = entry(PEER);
    let first_stamp = f.batch(1).stamp;
    f.receive_batch(1, [LOCAL.as_bytes(), peer.as_bytes()])
        .unwrap();
    assert_eq!(
        f.roster
            .snapshot(&f.control)
            .unwrap()
            .membership
            .unwrap()
            .members
            .len(),
        2
    );
    let batch = f.batch(2);
    let stamp = batch.stamp;
    assert_eq!(
        f.roster.replace_from_enter_view(
            &f.control,
            batch,
            [command(stamp, LOCAL), command(first_stamp, &peer)],
            |_| panic!("mixed batch must not resolve a UID")
        ),
        Err(Error::Roster(roster::Error::Stale))
    );
    assert!(f.roster.snapshot(&f.control).unwrap().membership.is_none());
    assert!(f.identity(first_stamp, 8).is_none());
    assert!(f.identity(stamp, 7).is_none());
    assert_eq!(
        f.receive_batch(2, [LOCAL.as_bytes(), peer.as_bytes()]),
        Err(Error::Roster(roster::Error::Duplicate))
    );
    f.receive_batch(3, [LOCAL.as_bytes(), peer.as_bytes()])
        .unwrap();
}

#[test]
fn rejects_foreign_duplicate_and_stale_batches_before_reading_commands() {
    let mut f = Fixture::new();
    let other = Fixture::new();
    let delayed = f.batch(2);
    let delayed_stamp = delayed.stamp;
    let no_commands = || std::iter::from_fn(|| panic!("rejected batch must not read a command"));
    let no_lookup = |_: &str| panic!("rejected batch must not resolve a UID");
    f.receive(1, LOCAL).unwrap();
    assert_eq!(
        f.roster
            .replace_from_enter_view(&f.control, other.batch(3), no_commands(), no_lookup),
        Err(Error::Roster(roster::Error::Stale))
    );
    let duplicate = f.batch(1);
    assert_eq!(
        f.roster
            .replace_from_enter_view(&f.control, duplicate, no_commands(), no_lookup),
        Err(Error::Roster(roster::Error::Duplicate))
    );
    assert!(f.roster.snapshot(&f.control).unwrap().membership.is_some());
    assert!(f.identity(f.batch(1).stamp, 7).is_some());
    f.control
        .update(f.control.snapshot().context, 2, Update::Placement(id(20)))
        .unwrap();
    assert_eq!(
        f.roster
            .replace_from_enter_view(&f.control, delayed, no_commands(), no_lookup),
        Err(Error::Roster(roster::Error::Stale))
    );
    assert!(f.identity(delayed_stamp, 7).is_none());
    assert!(f.identity(f.batch(1).stamp, 7).is_none());
    let local_after_move = LOCAL.replace("ctid=10", "ctid=20");
    assert_eq!(
        f.receive(2, &local_after_move),
        Err(Error::Roster(roster::Error::Duplicate))
    );
    f.receive(3, &local_after_move).unwrap();
    assert!(f.identity(delayed_stamp, 7).is_none());
    assert_eq!(
        f.identity(f.batch(3).stamp, 7),
        Some((MemberId(id(101)), "local="))
    );
}

#[test]
fn bounds_commands_batch_bytes_rows_fields_and_decoded_names() {
    let mut f = Fixture::new();
    assert_eq!(
        f.receive(1, vec![b'x'; MAX_COMMAND_BYTES + 1]),
        Err(Error::Limit)
    );

    let queries: Vec<_> = (8..8 + MAX_MEMBERS)
        .map(|slot| QUERY.replace("clid=9", &format!("clid={slot}")))
        .collect();
    let small_commands: Vec<_> = queries
        .chunks(128)
        .map(|rows| entry(&rows.join("|")))
        .collect();
    let payloads =
        std::iter::once(LOCAL.as_bytes()).chain(small_commands.iter().map(|cmd| cmd.as_bytes()));
    assert_eq!(f.receive_batch(2, payloads), Err(Error::Limit));

    let exact = LOCAL.replace("Local", &"\u{e9}".repeat(MAX_NAME_BYTES / 2));
    f.receive(3, exact).unwrap();
    let too_long = LOCAL.replace("Local", &"\u{e9}".repeat(MAX_NAME_BYTES / 2 + 1));
    assert_eq!(f.receive(4, too_long), Err(Error::Limit));
    let mut too_many_fields = String::from(LOCAL);
    for index in 0..MAX_FIELDS {
        too_many_fields.push_str(&format!(" extra_{index}=value"));
    }
    assert_eq!(f.receive(5, too_many_fields), Err(Error::Limit));

    let padding = "x".repeat(MAX_COMMAND_BYTES - 128);
    let large_commands: Vec<_> = queries
        .iter()
        .take(MAX_BATCH_BYTES / (MAX_COMMAND_BYTES - 128) + 1)
        .map(|row| entry(&format!("{row} client_description={padding}")))
        .collect();
    assert_eq!(
        f.receive_batch(6, large_commands.iter().map(|cmd| cmd.as_bytes())),
        Err(Error::Limit)
    );
    assert_eq!(
        f.receive_batch(7, std::iter::repeat(LOCAL.as_bytes())),
        Err(Error::Limit)
    );
}
