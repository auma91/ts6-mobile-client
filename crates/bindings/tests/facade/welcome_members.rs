use super::*;
use ts6_bindings::chat::{
    AuthenticatedNotification, ChannelTextError, Membership, Payloads, Peer,
    RosterChannelNotification, Scope,
};
use ts6_bindings::roster::{
    self, EnterViewError, MemberId, Stamp, TalkPower, WelcomeMembers, WelcomeOutcome,
};
use ts6_session::transport::welcome::members::{self, Completed};

type Client<'a, 'b> = Session<&'a Port<'b>, MockAudio, FakeClock>;

fn welcome(
    port: &Port<'_>,
    wire: &Wire,
    context: Context,
    peer: &str,
) -> (FixtureKeys, Welcome, Completed) {
    let mut driver = port.borrow_mut();
    let keys = authenticate(&mut driver, context);
    let token = wire.setup.get().unwrap();
    let mut decoder = Welcome::with_members(token);
    for (sequence, command) in [
        (1, "initserver aclid=7"),
        (2, "channellist cid=4 cpid=0 channel_order=0 channel_name=Lobby channel_flag_password=0"),
        (3, "notifycliententerview clid=7 ctid=4 client_nickname=Self client_type=0 client_unique_identifier=local"),
        (4, "channellistfinished"),
        (5, &format!("notifycliententerview clid=8 ctid=4 client_nickname=Peer client_type=0 client_unique_identifier={peer}")),
    ] {
        let step = decoder.receive_ordered(token, id(sequence), command.as_bytes()).unwrap();
        if let Some(incoming) = step.incoming() {
            wire.queued.set(Some(Frame { context, sequence, incoming }));
            let expected = match sequence {
                1 => Event::Admitted,
                4 => Event::Ready(id(4)),
                _ => panic!("unexpected setup frame"),
            };
            assert!(driver.poll() == Some((context, expected)));
        }
    }
    let completed = decoder.complete_member_view(token, id(6)).unwrap();
    (keys, decoder, completed)
}

fn lookup(uid: &str) -> Option<MemberId> {
    match uid {
        "local" => Some(MemberId(id(70))),
        "first" => Some(MemberId(id(80))),
        "second" => Some(MemberId(id(81))),
        _ => None,
    }
}

fn evidence(completed: Completed) -> WelcomeMembers<impl FnMut(&str) -> Option<MemberId>> {
    WelcomeMembers {
        completed: Some(completed),
        local: MemberId(id(70)),
        lookup,
    }
}

fn lose(session: &Client<'_, '_>, port: &Port<'_>, wire: &Wire) {
    wire.queued.set(Some(Frame {
        context: session.snapshot().context,
        sequence: 8,
        incoming: Incoming::Update(Update::Lost),
    }));
    let Some((scope, Event::Update(seq, update))) = port.borrow_mut().poll() else {
        panic!("expected driver loss");
    };
    session.update(scope, seq, update).unwrap();
    let lost = session.snapshot().cursor();
    assert_eq!(
        session.roster_snapshot(lost).unwrap_err(),
        roster::Error::NotReady
    );
    assert!(session.named_tree(lost).unwrap().is_empty());
    assert!(port.borrow_mut().poll().is_none());
}

fn authorize(session: &Client<'_, '_>, scope: Scope, sequence: u64, peer: u64) {
    session
        .replace_chat_membership(
            scope,
            id(sequence),
            Membership {
                local: id(70),
                peers: &[Peer {
                    uid: id(peer),
                    channel: Some(id(4)),
                    send_private: Capability::Unknown,
                }],
                send_server: Capability::Unknown,
                send_channel: Capability::Unknown,
            },
        )
        .unwrap();
}

fn text(
    scope: Scope,
    context: Context,
    stamp: Stamp,
    sequence: u64,
) -> RosterChannelNotification<'static> {
    RosterChannelNotification::at_ingress(
        AuthenticatedNotification {
            context,
            scope,
            sequence: id(sequence),
            bytes: b"notifytextmessage targetmode=2 msg=hello invokerid=8 invokername=Peer",
        },
        Some(stamp),
    )
}

#[test]
fn published_slots_follow_the_issued_cursor_across_chat_reconnect() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let (keys, _decoder, completed) = welcome(&port, &wire, candidate(), "first");
    let (session, outcome) = Session::open_driver_with_members(
        &port,
        candidate(),
        &keys,
        MockAudio::default(),
        FakeClock::default(),
        evidence(completed),
    )
    .unwrap();
    let first = session.snapshot();
    let old = Stamp {
        cursor: first.cursor(),
        sequence: id(6),
    };
    assert_eq!(outcome, WelcomeOutcome::Published(old));
    assert_ne!(first.context, candidate());
    assert_eq!(wire.registration.get(), Some(first.context));
    assert!(!first.view.microphone_open);
    assert_eq!(
        session.named_tree(old.cursor).unwrap()[0].name.as_deref(),
        Some("Lobby")
    );
    let view = session.roster_snapshot(old.cursor).unwrap();
    assert_eq!(view.talk, Capability::Unknown);
    let baseline = view.membership.unwrap();
    assert_eq!(baseline.sequence, 6);
    assert_eq!(baseline.local, MemberId(id(70)));
    assert_eq!(baseline.members.len(), 2);
    assert_eq!(baseline.members[1].id, MemberId(id(80)));
    assert_eq!(baseline.members[1].talk_power, TalkPower::Unknown);
    session.enable_chat(Payloads::default()).unwrap();
    let scope = session.chat_view(old.cursor).unwrap().scope;
    authorize(&session, scope, 1, 80);
    session
        .receive_roster_channel_text(text(scope, first.context, old, 2))
        .unwrap();
    lose(&session, &port, &wire);

    let next = Context::new(first.context.server, first.context.identity, id(4));
    let (keys, _fresh_decoder, completed) = welcome(&port, &wire, next, "second");
    let outcome = session
        .reconnect_driver_with_members(&port, next, &keys, evidence(completed))
        .unwrap();
    let cursor = session.snapshot().cursor();
    let fresh = Stamp {
        cursor,
        sequence: id(6),
    };
    assert_eq!(outcome, WelcomeOutcome::Published(fresh));
    assert_eq!(wire.registration.get(), Some(cursor.context));
    assert_ne!(cursor.context, first.context);
    assert_eq!(
        session.roster_snapshot(old.cursor).unwrap_err(),
        roster::Error::Stale
    );
    let baseline = session.roster_snapshot(cursor).unwrap().membership.unwrap();
    assert_eq!(baseline.members.len(), 2);
    assert_eq!(baseline.members[1].id, MemberId(id(81)));

    let current = session.chat_view(cursor).unwrap().scope;
    assert_ne!(scope, current);
    assert_eq!(
        session.receive_roster_channel_text(text(current, cursor.context, old, 1)),
        Err(ChannelTextError::Chat(Error::Stale.into()))
    );
    assert_eq!(
        session.receive_roster_channel_text(text(current, cursor.context, fresh, 1)),
        Err(ChannelTextError::Chat(Error::Unverified.into()))
    );
    authorize(&session, current, 2, 81);
    session
        .receive_roster_channel_text(text(current, cursor.context, fresh, 3))
        .unwrap();
    let messages = session.chat_view(cursor).unwrap().messages;
    assert_eq!(messages.len(), 2);
    assert_eq!(
        (messages[0].context, messages[0].sender),
        (first.context, id(80))
    );
    assert_eq!(
        (messages[1].context, messages[1].sender),
        (cursor.context, id(81))
    );
}

#[test]
fn foreign_driver_cannot_resume_chat_and_missing_evidence_binds_only_channels() {
    let wire = Wire::default();
    let other = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let session = open(&port, &wire);
    session.enable_chat(Payloads::default()).unwrap();
    lose(&session, &port, &wire);
    let lost = session.snapshot().cursor();
    let scope = session.chat_view(lost).unwrap().scope;
    let next = Context::new(lost.context.server, lost.context.identity, id(4));
    let foreign = RefCell::new(Driver::new(&other, FakeClock::default()));
    let (keys, _decoder, completed) = welcome(&foreign, &other, next, "first");
    assert_eq!(
        session.reconnect_driver_with_members(&foreign, next, &keys, evidence(completed)),
        Err(Error::Stale)
    );
    assert_eq!(other.registration.get(), None);
    assert_eq!(session.snapshot().cursor(), lost);
    assert_eq!(session.chat_view(lost).unwrap().scope, scope);

    let (keys, _fresh_decoder, _unused) = welcome(&port, &wire, next, "second");
    let outcome = session
        .reconnect_driver_with_members(
            &port,
            next,
            &keys,
            WelcomeMembers {
                completed: None,
                local: MemberId(id(70)),
                lookup: |_: &str| panic!("no completion"),
            },
        )
        .unwrap();
    assert_eq!(outcome, WelcomeOutcome::ChannelOnly);
    let cursor = session.snapshot().cursor();
    assert_eq!(wire.registration.get(), Some(cursor.context));
    assert_ne!(session.chat_view(cursor).unwrap().scope, scope);
    assert!(session
        .roster_snapshot(cursor)
        .unwrap()
        .membership
        .is_none());
}

#[test]
fn failed_lookup_preserves_the_tree_and_consumes_the_rejected_sequence() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let (keys, _decoder, completed) = welcome(&port, &wire, candidate(), "unknown");
    let (session, outcome) = Session::open_driver_with_members(
        &port,
        candidate(),
        &keys,
        MockAudio::default(),
        FakeClock::default(),
        evidence(completed),
    )
    .unwrap();
    assert_eq!(
        outcome,
        WelcomeOutcome::Rejected(members::Error::Roster(EnterViewError::UnmappedIdentity))
    );
    let cursor = session.snapshot().cursor();
    let view = session.roster_snapshot(cursor).unwrap();
    assert_eq!(view.rooms.unwrap()[0].id, id(4));
    assert!(view.membership.is_none());
    assert_eq!(
        session.replace_roster(
            Stamp {
                cursor,
                sequence: id(6)
            },
            MemberId(id(70)),
            &[]
        ),
        Err(roster::Error::Duplicate)
    );
}

#[test]
fn prefetched_update_and_revocation_during_lookup_leave_membership_unknown() {
    let wire = Wire::default();
    let port = RefCell::new(Driver::new(&wire, FakeClock::default()));
    let (keys, _decoder, completed) = welcome(&port, &wire, candidate(), "first");
    wire.first_bound_update.set(Some((
        7,
        Update::Permissions(id(4), Permissions::default()),
    )));
    let (session, outcome) = Session::open_driver_with_members(
        &port,
        candidate(),
        &keys,
        MockAudio::default(),
        FakeClock::default(),
        WelcomeMembers {
            completed: Some(completed),
            local: MemberId(id(70)),
            lookup: |_: &str| panic!("ineligible evidence"),
        },
    )
    .unwrap();
    assert_eq!(outcome, WelcomeOutcome::ChannelOnly);
    let cursor = session.snapshot().cursor();
    assert!(session
        .roster_snapshot(cursor)
        .unwrap()
        .membership
        .is_none());
    let Some((scope, Event::Update(seq, update))) = port.borrow_mut().poll() else {
        panic!("missing prefetched update");
    };
    session.update(scope, seq, update).unwrap();
    lose(&session, &port, &wire);
    let next = Context::new(cursor.context.server, cursor.context.identity, id(4));
    let (keys, mut decoder, completed) = welcome(&port, &wire, next, "second");
    let outcome = session
        .reconnect_driver_with_members(
            &port,
            next,
            &keys,
            WelcomeMembers {
                completed: Some(completed),
                local: MemberId(id(70)),
                lookup: |uid: &str| {
                    if uid == "second" {
                        decoder.invalidate_member_view(wire.setup.get().unwrap());
                    }
                    lookup(uid)
                },
            },
        )
        .unwrap();
    assert_eq!(outcome, WelcomeOutcome::Rejected(members::Error::Stale));
    let fresh = session.snapshot().cursor();
    assert_ne!(fresh.context, cursor.context);
    assert_eq!(
        session.named_tree(fresh).unwrap()[0].name.as_deref(),
        Some("Lobby")
    );
    assert!(session.roster_snapshot(fresh).unwrap().membership.is_none());
}
