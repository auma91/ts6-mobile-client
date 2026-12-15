use super::*;
use crate::chat::{Membership, Peer};
use crate::control::{Capability, DenialReason, Evidence, Room, Update};
use crate::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
use crate::roster::decoder::{EnterViewBatch, EnterViewCommand};
use crate::roster::{self, MemberId};

const ROOM: ChannelId = NonZeroU64::new(21).unwrap();
const SIDE: ChannelId = NonZeroU64::new(22).unwrap();
const LOCAL: NonZeroU64 = NonZeroU64::new(101).unwrap();
const PEER: NonZeroU64 = NonZeroU64::new(102).unwrap();
const OTHER: NonZeroU64 = NonZeroU64::new(103).unwrap();
const DENIED: Capability = Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);

const LOCAL_ROW: &str =
    "clid=7 ctid=21 client_nickname=Local client_type=0 client_unique_identifier=local=";
const PEER_ROW: &str =
    r"clid=9 ctid=21 client_nickname=Riley client_type=0 client_unique_identifier=fixture\/peer=";
const OTHER_ROW: &str =
    "clid=9 ctid=21 client_nickname=Riley client_type=0 client_unique_identifier=other=";
const NOTICE: &[u8] = b"notifytextmessage targetmode=2 msg=hello invokerid=9 invokername=Riley";
const MATCHING: &[u8] = br"notifytextmessage targetmode=2 msg=hello invokerid=9 invokername=Riley invokeruid=fixture\/peer=";
const OTHER_NOTICE: &[u8] =
    b"notifytextmessage targetmode=2 msg=hello invokerid=9 invokername=Riley invokeruid=other=";

fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

struct Fixture {
    chat: Chat,
    control: Control<MockTransport, MockAudio, FakeClock>,
    roster: Roster,
}

impl Fixture {
    fn new() -> Self {
        let keys = MockKey {
            server: id(1),
            identity: id(2),
            locked: false,
        };
        let mut control = Control::ready(
            Context::new(keys.server, keys.identity, id(1)),
            ROOM,
            &keys,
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
                        id: ROOM,
                        parent: None,
                        locked: false,
                        visible: Some(3),
                    },
                    Room {
                        id: SIDE,
                        parent: Some(ROOM),
                        locked: false,
                        visible: Some(2),
                    },
                ],
            )
            .unwrap();
        Self {
            chat: Chat::new(&control, Payloads::default()),
            roster: Roster::new(&control),
            control,
        }
    }

    fn install_roster(&mut self, sequence: u64, local: NonZeroU64, rows: &[&str]) -> Stamp {
        let stamp = Stamp {
            cursor: self.control.snapshot().cursor(),
            sequence: id(sequence),
        };
        let payload = format!("notifycliententerview {}", rows.join("|"));
        self.roster
            .replace_from_enter_view(
                &self.control,
                EnterViewBatch {
                    stamp,
                    local_slot: NonZeroU16::new(7).unwrap(),
                    local_member: MemberId(local),
                },
                [EnterViewCommand {
                    stamp,
                    payload: payload.as_bytes(),
                }],
                |uid| match uid {
                    "local=" => Some(MemberId(LOCAL)),
                    "fixture/peer=" => Some(MemberId(PEER)),
                    "other=" => Some(MemberId(OTHER)),
                    _ => None,
                },
            )
            .unwrap();
        stamp
    }

    fn install_chat(&mut self, sequence: u64, peers: &[(NonZeroU64, ChannelId)]) -> Scope {
        let scope = self.chat.sync(&self.control).unwrap();
        let peers: Vec<_> = peers
            .iter()
            .map(|&(uid, channel)| Peer {
                uid,
                channel: Some(channel),
                send_private: DENIED,
            })
            .collect();
        self.chat
            .replace_membership(
                &self.control,
                scope,
                id(sequence),
                Membership {
                    local: LOCAL,
                    peers: &peers,
                    send_server: DENIED,
                    send_channel: DENIED,
                },
            )
            .unwrap();
        scope
    }

    fn ingress<'a>(
        &self,
        scope: Scope,
        stamp: impl Into<Option<Stamp>>,
        sequence: u64,
        bytes: &'a [u8],
    ) -> RosterChannelNotification<'a> {
        RosterChannelNotification::at_ingress(
            AuthenticatedNotification {
                context: self.control.snapshot().context,
                scope,
                sequence: id(sequence),
                bytes,
            },
            stamp.into(),
        )
    }

    fn receive(&mut self, event: RosterChannelNotification<'_>) -> Result<(), Error> {
        receive_roster_channel_text(&mut self.chat, &self.control, &mut self.roster, event)
    }

    fn assert_history(&self, expected: &[(u64, NonZeroU64)]) {
        let messages: Vec<_> = self.chat.history().collect();
        assert_eq!(messages.len(), expected.len());
        for (message, &(sequence, sender)) in messages.into_iter().zip(expected) {
            assert_eq!(message.sequence(), id(sequence));
            assert_eq!(message.sender(), sender);
            assert_eq!(message.conversation(), Target::Channel(ROOM));
            assert_eq!(message.text(), "hello");
            assert_eq!(message.echo(), None);
        }
    }
}

#[test]
fn accepts_the_exact_uid_and_rejects_mismatched_metadata_without_losing_order() {
    let mut f = Fixture::new();
    let stamp = f.install_roster(1, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let scope = f.install_chat(1, &[(PEER, ROOM)]);
    let mismatch = br"notifytextmessage targetmode=2 msg=hello invokerid=9 invokername=Riley invokeruid=fixture\/Peer=";
    assert_eq!(
        f.receive(f.ingress(scope, stamp, 2, mismatch)),
        Err(Error::UnmappedSender)
    );
    f.receive(f.ingress(scope, stamp, 3, MATCHING)).unwrap();
    f.receive(f.ingress(scope, stamp, 4, NOTICE)).unwrap();
    f.assert_history(&[(3, PEER), (4, PEER)]);
}

#[test]
fn rejects_departure_slot_reuse_and_a_same_name_claim_under_the_new_view() {
    let mut f = Fixture::new();
    let original = f.install_roster(1, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let scope = f.install_chat(1, &[(PEER, ROOM), (OTHER, ROOM)]);
    let departed = f.ingress(scope, original, 2, MATCHING);
    let delayed_without_uid = f.ingress(scope, original, 3, NOTICE);
    f.roster
        .apply(
            &f.control,
            Stamp {
                sequence: id(2),
                ..original
            },
            roster::Update::Left {
                member: MemberId(PEER),
                channel: ROOM,
            },
        )
        .unwrap();
    assert_eq!(f.receive(departed), Err(Error::UnmappedSender));

    let current = f.install_roster(3, LOCAL, &[LOCAL_ROW, OTHER_ROW]);
    assert_eq!(f.receive(delayed_without_uid), Err(Error::UnmappedSender));
    assert_eq!(
        f.receive(f.ingress(scope, current, 4, MATCHING)),
        Err(Error::UnmappedSender)
    );
    f.receive(f.ingress(scope, current, 5, OTHER_NOTICE))
        .unwrap();
    f.assert_history(&[(5, OTHER)]);
}

#[test]
fn rejects_previous_placement_and_foreign_connection_without_advancing_chat() {
    let mut f = Fixture::new();
    let old_stamp = f.install_roster(1, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let old_scope = f.install_chat(1, &[(PEER, ROOM)]);
    let delayed = f.ingress(old_scope, old_stamp, 3, MATCHING);
    let context = f.control.snapshot().context;
    f.control
        .update(context, 2, Update::Placement(SIDE))
        .unwrap();
    f.control
        .update(context, 3, Update::Placement(ROOM))
        .unwrap();
    let stamp = f.install_roster(2, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let scope = f.install_chat(2, &[(PEER, ROOM)]);

    let mut foreign = Fixture::new();
    let foreign_stamp = foreign.install_roster(1, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let foreign_scope = foreign.install_chat(1, &[(PEER, ROOM)]);
    let stale = Err(Error::Chat(control::Error::Stale.into()));
    assert_eq!(f.receive(delayed), stale);
    assert_eq!(
        f.receive(foreign.ingress(foreign_scope, foreign_stamp, 3, MATCHING)),
        stale
    );
    assert_eq!(
        f.receive(f.ingress(scope, foreign_stamp, 3, MATCHING)),
        stale
    );
    f.receive(f.ingress(scope, stamp, 3, MATCHING)).unwrap();
    f.assert_history(&[(3, PEER)]);
}

#[test]
fn requires_fresh_evidence_after_roster_and_chat_gaps() {
    let mut f = Fixture::new();
    let original = f.install_roster(1, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let scope = f.install_chat(1, &[(PEER, ROOM)]);
    let delayed = f.ingress(scope, original, 2, MATCHING);
    assert_eq!(
        f.roster.apply(
            &f.control,
            Stamp {
                sequence: id(3),
                ..original
            },
            roster::Update::Left {
                member: MemberId(PEER),
                channel: ROOM,
            },
        ),
        Err(roster::Error::Resync)
    );
    assert_eq!(f.receive(delayed), Err(Error::UnmappedSender));
    let without_view = f.ingress(scope, None, 3, MATCHING);
    let fresh = f.install_roster(4, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    assert_eq!(f.receive(without_view), Err(Error::UnmappedSender));
    f.receive(f.ingress(scope, fresh, 4, MATCHING)).unwrap();

    assert_eq!(
        f.receive(f.ingress(scope, fresh, 6, MATCHING)),
        Err(Error::Chat(crate::chat::Error::Gap))
    );
    assert_eq!(
        f.receive(f.ingress(scope, fresh, 7, MATCHING)),
        Err(Error::Chat(control::Error::Unverified.into()))
    );
    let scope = f.install_chat(8, &[(PEER, ROOM)]);
    f.receive(f.ingress(scope, fresh, 9, MATCHING)).unwrap();
    f.assert_history(&[(4, PEER), (9, PEER)]);
}

#[test]
fn requires_roster_and_chat_to_agree_without_granting_chat_access() {
    let mut f = Fixture::new();
    let wrong_local =
        "clid=7 ctid=21 client_nickname=Local client_type=0 client_unique_identifier=other=";
    let remote = PEER_ROW.replace("ctid=21", "ctid=22");
    let scope = f.install_chat(1, &[(PEER, ROOM)]);
    let stamp = f.install_roster(1, OTHER, &[wrong_local, PEER_ROW]);
    assert_eq!(
        f.receive(f.ingress(scope, stamp, 2, MATCHING)),
        Err(Error::Chat(crate::chat::Error::InvalidMembership))
    );
    let stamp = f.install_roster(2, LOCAL, &[LOCAL_ROW, &remote]);
    assert_eq!(
        f.receive(f.ingress(scope, stamp, 3, MATCHING)),
        Err(Error::UnmappedSender)
    );
    let stamp = f.install_roster(3, LOCAL, &[LOCAL_ROW, OTHER_ROW]);
    let wrong_chat_target = Err(Error::Chat(control::Error::WrongTarget.into()));
    assert_eq!(
        f.receive(f.ingress(scope, stamp, 4, NOTICE)),
        wrong_chat_target
    );

    let stamp = f.install_roster(4, LOCAL, &[LOCAL_ROW, PEER_ROW]);
    let scope = f.install_chat(5, &[(PEER, SIDE)]);
    assert_eq!(
        f.receive(f.ingress(scope, stamp, 6, MATCHING)),
        wrong_chat_target
    );
    let scope = f.install_chat(7, &[(PEER, ROOM)]);
    f.receive(f.ingress(scope, stamp, 8, MATCHING)).unwrap();
    f.assert_history(&[(8, PEER)]);
    let draft = f
        .chat
        .draft(&f.control, scope, Target::Channel(ROOM), "reply")
        .unwrap();
    assert_eq!(
        f.chat.send(&mut f.control, draft, id(1)),
        Err(control::Error::Denied.into())
    );
}
