use super::*;
use crate::roster::{MemberId, Roster, TalkPower};
use crate::transport::welcome::members::{self, Completed};
use crate::transport::welcome::{Error as WelcomeError, Step, Welcome};

fn authenticating() -> (TestDriver, Rc<Lab>, Time) {
    let (mut driver, lab, time) = start();
    verify(&mut driver, &lab);
    driver.authenticate(context(), &keys()).unwrap();
    (driver, lab, time)
}

const MEMBER_ROOM: &[u8] =
    b"channellist cid=4 cpid=0 channel_order=0 channel_name=Lobby channel_flag_password=0";
const SELF_ENTRY: &[u8] =
    b"notifycliententerview clid=7 ctid=4 client_nickname=Self client_type=0 client_unique_identifier=self";
const PEER_ENTRY: &[u8] = br"notifycliententerview clid=8 ctid=4 client_nickname=Peer\sOne client_type=0 client_unique_identifier=peer client_flag_talking=1 client_description=discarded";

fn start_member_welcome(driver: &mut TestDriver, lab: &Lab, candidate: Context) -> Welcome {
    let token = lab.setup.get().unwrap();
    let mut welcome = Welcome::with_members(token);
    let step = welcome
        .receive_ordered(token, id(1), b"initserver aclid=7")
        .unwrap();
    frame(lab, candidate, 1, step.incoming().unwrap());
    assert_eq!(driver.poll(), Some((candidate, Event::Admitted)));
    welcome.receive_ordered(token, id(2), MEMBER_ROOM).unwrap();
    welcome
}

fn finish_member_welcome(
    driver: &mut TestDriver,
    lab: &Lab,
    candidate: Context,
    welcome: &mut Welcome,
    sequence: u64,
) {
    let token = lab.setup.get().unwrap();
    let step = welcome
        .receive_ordered(token, id(sequence), b"channellistfinished")
        .unwrap();
    frame(lab, candidate, sequence, step.incoming().unwrap());
    assert_eq!(driver.poll(), Some((candidate, Event::Ready(id(4)))));
}

fn member_id(uid: &str) -> Option<MemberId> {
    match uid {
        "self" => Some(MemberId(id(70))),
        "peer" => Some(MemberId(id(80))),
        "replacement" => Some(MemberId(id(81))),
        _ => None,
    }
}

fn completed_members(
    driver: &mut TestDriver,
    lab: &Lab,
    candidate: Context,
) -> (Welcome, Completed) {
    let token = lab.setup.get().unwrap();
    let mut welcome = start_member_welcome(driver, lab, candidate);
    welcome.receive_ordered(token, id(3), SELF_ENTRY).unwrap();
    welcome.receive_ordered(token, id(4), PEER_ENTRY).unwrap();
    let members = welcome.complete_member_view(token, id(5)).unwrap();
    finish_member_welcome(driver, lab, candidate, &mut welcome, 6);
    (welcome, members)
}

#[test]
fn member_welcome_publishes_from_independent_boundary_after_the_tree() {
    let (mut driver, lab, time) = authenticating();
    let token = lab.setup.get().unwrap();
    let mut welcome = start_member_welcome(&mut driver, &lab, context());
    welcome.receive_ordered(token, id(3), SELF_ENTRY).unwrap();
    finish_member_welcome(&mut driver, &lab, context(), &mut welcome, 4);
    welcome.receive_ordered(token, id(5), PEER_ENTRY).unwrap();
    let completed = welcome.complete_member_view(token, id(6)).unwrap();
    let driver = RefCell::new(driver);
    let admitted = Driver::ready_with_members(
        &driver,
        context(),
        &keys(),
        MockAudio::default(),
        time,
        Some(completed),
    )
    .unwrap();
    let control = admitted.control;
    let initial = control.snapshot();
    assert_eq!(lab.registration.get(), Some(initial.context));
    assert_ne!(initial.context, context());
    let mut roster = Roster::new(&control);
    let local = MemberId(id(70));
    let stamp = admitted
        .members
        .unwrap()
        .publish(&driver, &control, &mut roster, local, member_id)
        .unwrap();
    assert_eq!(stamp.cursor, initial.cursor());
    assert_eq!(stamp.sequence, id(6));
    let view = roster.snapshot(&control).unwrap();
    let membership = view.membership.unwrap();
    assert_eq!(membership.local, local);
    assert_eq!(membership.members.len(), 2);
    let peer = &membership.members[&MemberId(id(80))];
    assert_eq!(peer.name.as_str(), "Peer One");
    assert_eq!(peer.talk_power, TalkPower::Unknown);
    assert_eq!(view.talk, Capability::Unknown);
    assert!(!control.snapshot().view.microphone_open);
    let peer = roster
        .resolve_slot(&control, stamp, NonZeroU16::new(8).unwrap())
        .unwrap();
    assert!(peer.server_uid() == "peer");
}

#[test]
fn member_welcome_absent_or_partial_evidence_preserves_normal_welcome() {
    for evidence in ["missing boundary", "partial self row", "unmapped peer"] {
        let (mut driver, lab, time) = authenticating();
        let token = lab.setup.get().unwrap();
        let mut welcome = start_member_welcome(&mut driver, &lab, context());
        let local = if evidence == "partial self row" {
            &b"notifycliententerview clid=7 ctid=4"[..]
        } else {
            SELF_ENTRY
        };
        welcome.receive_ordered(token, id(3), local).unwrap();
        welcome.receive_ordered(token, id(4), PEER_ENTRY).unwrap();
        let completed = if evidence == "missing boundary" {
            None
        } else {
            let result = welcome.complete_member_view(token, id(5));
            if evidence == "partial self row" {
                assert_eq!(result.err(), Some(members::Error::Incomplete));
                None
            } else {
                Some(result.unwrap())
            }
        };
        finish_member_welcome(&mut driver, &lab, context(), &mut welcome, 6);
        let driver = RefCell::new(driver);
        let admitted = Driver::ready_with_members(
            &driver,
            context(),
            &keys(),
            MockAudio::default(),
            time,
            completed,
        )
        .unwrap();
        let control = admitted.control;
        let mut roster = Roster::new(&control);
        if evidence == "unmapped peer" {
            assert_eq!(
                admitted.members.unwrap().publish(
                    &driver,
                    &control,
                    &mut roster,
                    MemberId(id(70)),
                    |uid| member_id(uid).filter(|member| *member == MemberId(id(70)))
                ),
                Err(members::Error::Roster(
                    crate::roster::decoder::Error::UnmappedIdentity
                ))
            );
        } else {
            assert!(admitted.members.is_none());
        }
        let snapshot = control.snapshot();
        assert_eq!(
            control.room_name(snapshot.cursor(), id(4)),
            Ok(Some("Lobby"))
        );
        assert!(roster.snapshot(&control).unwrap().membership.is_none());
    }
}

#[test]
fn member_welcome_discards_partial_post_tree_entries_without_losing_the_tree() {
    for partial in [
        &b"notifycliententerview clid=8 ctid=4"[..],
        b"notifycliententerview",
        b"notifycliententerview ",
        b"notifycliententerview\tclid=8",
    ] {
        check_partial_entry(partial);
    }
}

fn check_partial_entry(partial: &[u8]) {
    let (mut driver, lab, time) = authenticating();
    let token = lab.setup.get().unwrap();
    let mut welcome = start_member_welcome(&mut driver, &lab, context());
    welcome.receive_ordered(token, id(3), SELF_ENTRY).unwrap();
    finish_member_welcome(&mut driver, &lab, context(), &mut welcome, 4);

    for (sequence, entry) in [(5, partial), (6, PEER_ENTRY)] {
        assert!(matches!(
            welcome.receive_ordered(token, id(sequence), entry),
            Ok(Step::Collecting)
        ));
    }
    assert_eq!(
        welcome.complete_member_view(token, id(7)).err(),
        Some(members::Error::Incomplete)
    );
    assert_eq!(
        welcome.receive_ordered(token, id(8), b"error id=1").err(),
        Some(WelcomeError::Finished)
    );

    let driver = RefCell::new(driver);
    let admitted = Driver::ready_with_members(
        &driver,
        context(),
        &keys(),
        MockAudio::default(),
        time,
        None,
    )
    .unwrap();
    assert!(admitted.members.is_none());
    let control = admitted.control;
    let cursor = control.snapshot().cursor();
    assert_eq!(control.room_name(cursor, id(4)), Ok(Some("Lobby")));
    assert!(Roster::new(&control)
        .snapshot(&control)
        .unwrap()
        .membership
        .is_none());
}

#[test]
fn member_welcome_revoked_in_final_uid_lookup_installs_no_baseline_or_slots() {
    let (mut driver, lab, time) = authenticating();
    let token = lab.setup.get().unwrap();
    let (mut welcome, completed) = completed_members(&mut driver, &lab, context());
    let driver = RefCell::new(driver);
    let admitted = Driver::ready_with_members(
        &driver,
        context(),
        &keys(),
        MockAudio::default(),
        time,
        Some(completed),
    )
    .unwrap();
    let control = admitted.control;
    let mut roster = Roster::new(&control);
    let mut lookups = 0;
    let result = admitted.members.unwrap().publish(
        &driver,
        &control,
        &mut roster,
        MemberId(id(70)),
        |uid| {
            lookups += 1;
            if uid == "peer" {
                assert_eq!(lookups, 2);
                welcome.invalidate_member_view(token);
            }
            member_id(uid)
        },
    );
    assert_eq!(lookups, 2);
    assert_eq!(result, Err(members::Error::Stale));
    assert!(roster.snapshot(&control).unwrap().membership.is_none());
    let stamp = crate::roster::Stamp {
        cursor: control.snapshot().cursor(),
        sequence: id(5),
    };
    for slot in [7, 8] {
        assert!(roster
            .resolve_slot(&control, stamp, NonZeroU16::new(slot).unwrap())
            .is_none());
    }
}

#[test]
fn member_welcome_revokes_on_peer_movement_or_departure() {
    for change in [
        "notifyclientmoved clid=8 ctid=9",
        "notifyclientleftview clid=8",
    ] {
        let (mut driver, lab, time) = authenticating();
        let token = lab.setup.get().unwrap();
        let mut welcome = start_member_welcome(&mut driver, &lab, context());
        welcome.receive_ordered(token, id(3), SELF_ENTRY).unwrap();
        welcome.receive_ordered(token, id(4), PEER_ENTRY).unwrap();
        let completed = welcome.complete_member_view(token, id(5)).unwrap();
        welcome
            .receive_ordered(token, id(6), change.as_bytes())
            .unwrap();
        finish_member_welcome(&mut driver, &lab, context(), &mut welcome, 7);
        let driver = RefCell::new(driver);
        let admitted = Driver::ready_with_members(
            &driver,
            context(),
            &keys(),
            MockAudio::default(),
            time,
            Some(completed),
        )
        .unwrap();
        assert!(admitted.members.is_none());
        assert_eq!(admitted.control.snapshot().view.channel, Some(id(4)));
    }
}

#[test]
fn member_welcome_refuses_updates_during_binding_or_before_publication() {
    for change in [
        "binding",
        "prefetched",
        "backend interruption",
        "control interruption",
        "driver frame",
    ] {
        let (mut driver, lab, time) = authenticating();
        let (mut welcome, completed) = completed_members(&mut driver, &lab, context());
        if change == "binding" {
            lab.queued.borrow_mut().push_back(Ok(Frame {
                context: context(),
                sequence: 7,
                incoming: Incoming::Update(Update::Interrupted),
            }));
            // The backend sees a setup interruption before the driver's bind
            // inspection. It invalidates the original evidence at origin.
            welcome.invalidate_member_view(lab.setup.get().unwrap());
        }
        if change == "prefetched" {
            // Lab assigns these sequences 3 through 7. Only 7 is fresh
            // relative to the channel completion at 6.
            lab.updates_on_bind
                .borrow_mut()
                .extend([Update::Interrupted; 5]);
        }
        let driver = RefCell::new(driver);
        let admitted = Driver::ready_with_members(
            &driver,
            context(),
            &keys(),
            MockAudio::default(),
            time,
            Some(completed),
        )
        .unwrap();
        let mut control = admitted.control;
        let mut roster = Roster::new(&control);
        let scope = control.snapshot().context;
        let pending = admitted.members;
        match change {
            "binding" | "prefetched" => assert!(pending.is_none()),
            "backend interruption" => welcome.invalidate_member_view(lab.setup.get().unwrap()),
            "control interruption" => control.interrupt(),
            "driver frame" => {
                frame(&lab, scope, 7, Incoming::Update(Update::Placement(id(4))));
                driver.borrow_mut().poll();
            }
            _ => unreachable!(),
        }
        if !matches!(change, "binding" | "prefetched") {
            assert_eq!(
                pending.unwrap().publish(
                    &driver,
                    &control,
                    &mut roster,
                    MemberId(id(70)),
                    |_| panic!("stale evidence reached identity lookup")
                ),
                Err(members::Error::Stale)
            );
        }
        assert!(roster.snapshot(&control).unwrap().membership.is_none());
    }
}

#[test]
fn member_welcome_cannot_mix_decoders_with_the_same_setup_token() {
    let (mut driver, lab, time) = authenticating();
    let token = lab.setup.get().unwrap();
    let (_owner, _) = completed_members(&mut driver, &lab, context());
    let mut other = Welcome::with_members(token);
    other
        .receive_ordered(token, id(1), b"initserver aclid=7")
        .unwrap();
    other.receive_ordered(token, id(3), SELF_ENTRY).unwrap();
    other.receive_ordered(token, id(4), PEER_ENTRY).unwrap();
    let wrong = other.complete_member_view(token, id(5)).unwrap();
    let driver = RefCell::new(driver);
    let admitted = Driver::ready_with_members(
        &driver,
        context(),
        &keys(),
        MockAudio::default(),
        time,
        Some(wrong),
    )
    .unwrap();
    assert!(admitted.members.is_none());
    assert_eq!(admitted.control.snapshot().view.channel, Some(id(4)));
}

#[test]
fn member_welcome_reconnect_keeps_original_cursor_and_rebinds_a_reused_slot() {
    let (mut driver, lab, time) = authenticating();
    let obsolete_token = lab.setup.get().unwrap();
    let (_welcome, completed) = completed_members(&mut driver, &lab, context());
    let driver = RefCell::new(driver);
    let admitted = Driver::ready_with_members(
        &driver,
        context(),
        &keys(),
        MockAudio::default(),
        time,
        Some(completed),
    )
    .unwrap();
    let mut control = admitted.control;
    let first = control.snapshot().context;
    let mut old_roster = Roster::new(&control);
    let local = MemberId(id(70));
    let slot = NonZeroU16::new(8).unwrap();
    let old_stamp = admitted
        .members
        .unwrap()
        .publish(&driver, &control, &mut old_roster, local, member_id)
        .unwrap();
    assert_eq!(
        old_roster
            .resolve_slot(&control, old_stamp, slot)
            .unwrap()
            .member
            .id,
        MemberId(id(80))
    );
    dispatch(&driver, &lab, &mut control, 7, Update::Lost);
    assert!(old_roster.resolve_slot(&control, old_stamp, slot).is_none());

    let candidate = Context::new(first.server, first.identity, id(4));
    lab.identity.take();
    authenticate_next(&mut driver.borrow_mut(), &lab, first, candidate);
    let token = lab.setup.get().unwrap();
    let mut welcome = start_member_welcome(&mut driver.borrow_mut(), &lab, candidate);
    assert_eq!(
        welcome
            .receive_ordered(obsolete_token, id(99), PEER_ENTRY)
            .err(),
        Some(WelcomeError::Stale)
    );
    assert_eq!(
        welcome.complete_member_view(obsolete_token, id(99)).err(),
        Some(members::Error::Stale)
    );
    welcome.invalidate_member_view(obsolete_token);
    welcome.receive_ordered(token, id(3), SELF_ENTRY).unwrap();
    welcome.receive_ordered(token, id(4),
        b"notifycliententerview clid=8 ctid=4 client_nickname=Replacement client_type=0 client_unique_identifier=replacement"
    ).unwrap();
    let completed = welcome.complete_member_view(token, id(5)).unwrap();
    finish_member_welcome(&mut driver.borrow_mut(), &lab, candidate, &mut welcome, 6);
    let admitted =
        Driver::reconnect_with_members(&driver, candidate, &keys(), &mut control, Some(completed))
            .unwrap()
            .unwrap();
    let new_cursor = control.snapshot().cursor();
    let mut roster = Roster::new(&control);
    let stamp = admitted
        .publish(&driver, &control, &mut roster, local, member_id)
        .unwrap();
    assert_eq!(stamp.cursor, new_cursor);
    assert_ne!(old_stamp.cursor.context, stamp.cursor.context);
    assert_eq!(old_stamp.sequence, stamp.sequence);
    assert!(old_roster.resolve_slot(&control, old_stamp, slot).is_none());
    assert!(roster.resolve_slot(&control, old_stamp, slot).is_none());
    assert_eq!(
        roster
            .resolve_slot(&control, stamp, slot)
            .unwrap()
            .member
            .id,
        MemberId(id(81))
    );
}

#[test]
fn welcome_uses_own_id_and_complete_tree_before_muted_handoff() {
    let (mut driver, lab, time) = authenticating();
    let token = lab.setup.get().unwrap();
    let mut welcome = Welcome::new(token);
    let init = welcome
        .receive(token, b"initserver aclid=7 acn=Sky")
        .unwrap();
    frame(&lab, context(), 1, init.incoming().unwrap());
    assert_eq!(driver.poll(), Some((context(), Event::Admitted)));

    // Self can arrive before the parent and the preceding sibling. A matching
    // nickname on another client must never decide where our microphone goes.
    for command in [
        r"channellist cid=23 cpid=9 channel_order=0 channel_name=Night\sShift channel_flag_password=1",
        "notifycliententerview clid=7 ctid=23 client_nickname=Sky",
        "notifycliententerview clid=6 ctid=2 client_nickname=Sky",
        r"channellist cid=9 cpid=0 channel_order=2 channel_name=Games channel_flag_password=0|cid=2 cpid=0 channel_order=0 channel_name=Lobby channel_flag_password=0",
    ] {
        assert_eq!(
            welcome
                .receive(token, command.as_bytes())
                .unwrap()
                .incoming(),
            None
        );
        assert_eq!(driver.phase(), Phase::Synchronizing);
        assert!(lab.registration.get().is_none());
    }
    let finished = welcome.receive(token, b"channellistfinished").unwrap();
    frame(&lab, context(), 2, finished.incoming().unwrap());
    assert_eq!(driver.poll(), Some((context(), Event::Ready(id(23)))));
    let driver = RefCell::new(driver);
    let permissions = Permissions {
        talk: Capability::Available(Evidence::Synthetic),
        ..Permissions::default()
    };
    let first = Update::Permissions(id(23), permissions);
    lab.updates_on_bind.borrow_mut().push(first);
    let mut session = client(&driver, time);
    let snapshot = session.snapshot();
    let scope = snapshot.context;
    assert_eq!(snapshot.tree_revision, 1);
    assert_eq!(snapshot.view.channel, Some(id(23)));
    assert!(!snapshot.view.microphone_open);
    assert!(!snapshot.view.mic_allowed);
    let tree = session.tree(snapshot.cursor()).unwrap();
    assert_eq!(
        tree.iter().map(|room| room.id.get()).collect::<Vec<_>>(),
        [2, 9, 23]
    );
    assert_eq!(tree[2].parent, Some(id(9)));
    assert!(tree[2].locked);
    assert!(tree.iter().all(|room| room.visible.is_none()));
    assert_eq!(
        session.room_name(snapshot.cursor(), id(23)),
        Ok(Some("Night Shift"))
    );
    assert_eq!(session.update(scope, 2, first), Err(Error::Duplicate));
    let Some((owner, Event::Update(sequence, update))) = driver.borrow_mut().poll() else {
        panic!("missing first bound update")
    };
    assert_eq!((owner, sequence, update), (scope, 3, first));
    session.update(owner, sequence, update).unwrap();
    assert_eq!(session.snapshot().view.permissions, permissions);
    assert_eq!(
        session.room_name(snapshot.cursor(), id(23)),
        Err(Error::Stale)
    );
    assert_eq!(
        session.room_name(session.snapshot().cursor(), id(9)),
        Ok(Some("Games"))
    );
    assert!(lab.sent.get().is_none());
}

fn decode(token: SetupToken, name: &str) -> (Incoming, Incoming) {
    let mut welcome = Welcome::new(token);
    let admission = welcome
        .receive(token, b"initserver aclid=7")
        .unwrap()
        .incoming()
        .unwrap();
    let room = format!(
        "channellist cid=4 cpid=0 channel_order=0 channel_name={name} channel_flag_password=0"
    );
    welcome.receive(token, room.as_bytes()).unwrap();
    welcome
        .receive(token, b"notifycliententerview clid=7 ctid=4")
        .unwrap();
    let view = welcome
        .receive(token, b"channellistfinished")
        .unwrap()
        .incoming()
        .unwrap();
    (admission, view)
}

fn complete(token: SetupToken, name: &str) -> Incoming {
    decode(token, name).1
}

#[test]
fn welcome_foreign_admission_cannot_consume_the_local_sequence() {
    let (_a, lab_a, _) = authenticating();
    let (mut b, lab_b, _) = authenticating();
    let (foreign, _) = decode(lab_a.setup.get().unwrap(), "Foreign");
    let (local, view) = decode(lab_b.setup.get().unwrap(), "Local");

    frame(&lab_b, context(), 99, foreign);
    assert_eq!(b.poll(), None);
    assert_eq!(b.phase(), Phase::Authenticating);
    frame(&lab_b, context(), 1, local);
    assert_eq!(b.poll(), Some((context(), Event::Admitted)));
    frame(&lab_b, context(), 2, view);
    assert_eq!(b.poll(), Some((context(), Event::Ready(id(4)))));
}

#[test]
fn welcome_only_local_queued_admission_requires_quit_on_cancel() {
    let (_a, lab_a, _) = authenticating();
    for local in [false, true] {
        let (mut b, lab_b, _) = authenticating();
        let source = if local { &lab_b } else { &lab_a };
        let (admission, _) = decode(source.setup.get().unwrap(), "Lobby");
        frame(&lab_b, context(), 1, admission);
        let phase = b.cancel_setup(context()).unwrap();
        assert_eq!(lab_b.quits.get(), usize::from(local));
        assert_eq!(phase, if local { Phase::Closing } else { Phase::Closed });
    }
}

fn synchronize_named(driver: &mut TestDriver, lab: &Lab, candidate: Context, name: &str) {
    frame(lab, candidate, 2, complete(lab.setup.get().unwrap(), name));
    assert_eq!(driver.poll(), Some((candidate, Event::Ready(id(4)))));
}

#[test]
fn welcome_cannot_publish_on_another_driver_with_identical_ids() {
    let (mut a, lab_a, time_a) = start();
    admit(&mut a, &lab_a);
    let (foreign_admission, foreign) = decode(lab_a.setup.get().unwrap(), "Foreign");
    let (mut b, lab_b, time) = start();
    admit(&mut b, &lab_b);
    frame(&lab_b, context(), 99, foreign);
    assert_eq!(b.poll(), None);
    assert_eq!(b.phase(), Phase::Synchronizing);
    let (own_admission, own) = decode(lab_b.setup.get().unwrap(), "Local");
    frame(&lab_b, context(), 7, own);
    assert_eq!(b.poll(), Some((context(), Event::Ready(id(4)))));
    let driver = RefCell::new(b);
    let mut session = client(&driver, time);
    let snapshot = session.snapshot();
    synchronize_named(&mut a, &lab_a, context(), "Foreign");
    let other = RefCell::new(a);
    let foreign_session = client(&other, time_a);
    let foreign_cursor = foreign_session.snapshot().cursor();
    assert_eq!(
        foreign_session.room_name(foreign_cursor, id(4)),
        Ok(Some("Foreign"))
    );
    assert_eq!(session.room_name(foreign_cursor, id(4)), Err(Error::Stale));
    assert_eq!(
        session.room_name(snapshot.cursor(), id(4)),
        Ok(Some("Local"))
    );
    assert_eq!(
        session.replace_tree(snapshot.context, 7, &[]),
        Err(Error::Duplicate)
    );
    // Relabeling setup work with the issued context cannot consume a bound
    // sequence, even when the original setup token matches.
    for late in [
        foreign_admission,
        own_admission,
        complete(lab_b.setup.get().unwrap(), "Late"),
    ] {
        frame(&lab_b, snapshot.context, 99, late);
        assert_eq!(driver.borrow_mut().poll(), None);
    }
    dispatch(&driver, &lab_b, &mut session, 8, Update::Placement(id(4)));
    assert_eq!(
        session.room_name(session.snapshot().cursor(), id(4)),
        Ok(Some("Local"))
    );
}

#[test]
fn welcome_reconnect_discards_rejected_views_and_preserves_bound_order() {
    let (mut driver, lab, time) = start();
    admit(&mut driver, &lab);
    synchronize_named(&mut driver, &lab, context(), "First");
    let driver = RefCell::new(driver);
    let mut session = client(&driver, time);
    let old = session.snapshot();
    assert_eq!(session.room_name(old.cursor(), id(4)), Ok(Some("First")));
    dispatch(&driver, &lab, &mut session, 3, Update::Lost);
    let lost = session.snapshot();
    assert_eq!(session.room_name(old.cursor(), id(4)), Err(Error::Stale));
    assert_eq!(session.room_name(lost.cursor(), id(4)), Ok(None));

    lab.identity.take();
    let rejected = Context::new(id(1), id(2), id(4));
    admit_next(&mut driver.borrow_mut(), &lab, old.context, rejected);
    let expired = lab.setup.get().unwrap();
    let (late_admission, late_view) = decode(expired, "Expired");
    synchronize_named(&mut driver.borrow_mut(), &lab, rejected, "Rejected");
    lab.updates_on_bind
        .borrow_mut()
        .push(Update::Placement(id(5)));
    assert_eq!(
        Driver::reconnect(&driver, rejected, &keys(), &mut session),
        Err(Error::WrongTarget)
    );
    assert_eq!(session.snapshot(), lost);
    assert!(session.tree(lost.cursor()).unwrap().is_empty());
    assert_eq!(session.room_name(lost.cursor(), id(4)), Ok(None));
    lab.drained.set(Some(Ok(())));
    assert_eq!(driver.borrow_mut().poll(), None);

    let next = Context::new(id(1), id(2), id(5));
    authenticate_next(&mut driver.borrow_mut(), &lab, rejected, next);
    frame(&lab, next, 99, late_admission);
    assert_eq!(driver.borrow_mut().poll(), None);
    assert_eq!(driver.borrow().phase(), Phase::Authenticating);
    let (admission, view) = decode(lab.setup.get().unwrap(), "Current");
    frame(&lab, next, 1, admission);
    assert_eq!(driver.borrow_mut().poll(), Some((next, Event::Admitted)));
    frame(&lab, next, 88, late_view);
    assert_eq!(driver.borrow_mut().poll(), None);
    frame(&lab, next, 2, view);
    assert_eq!(
        driver.borrow_mut().poll(),
        Some((next, Event::Ready(id(4))))
    );
    let updates = [
        Update::Permissions(id(4), Permissions::default()),
        Update::Placement(id(4)),
    ];
    lab.updates_on_bind.borrow_mut().extend(updates);
    Driver::reconnect(&driver, next, &keys(), &mut session).unwrap();
    let current = session.snapshot();
    assert_eq!(current.tree_revision, 1);
    assert_eq!(
        session.room_name(current.cursor(), id(4)),
        Ok(Some("Current"))
    );
    assert_eq!(
        session.update(old.context, 90, Update::Lost),
        Err(Error::Stale)
    );
    assert_eq!(
        session.update(current.context, 2, Update::Lost),
        Err(Error::Duplicate)
    );
    for (sequence, update) in [3, 4].into_iter().zip(updates) {
        assert_eq!(
            driver.borrow_mut().poll(),
            Some((current.context, Event::Update(sequence, update)))
        );
        session.update(current.context, sequence, update).unwrap();
    }
    assert_eq!(driver.borrow_mut().poll(), None);
    session.close();
    assert_eq!(
        session.room_name(session.snapshot().cursor(), id(4)),
        Ok(None)
    );
}

#[test]
fn welcome_names_expire_only_on_a_confirmed_replacement_even_with_reused_ids() {
    let (mut driver, lab, time) = start();
    admit(&mut driver, &lab);
    synchronize_named(&mut driver, &lab, context(), "Lobby");
    let driver = RefCell::new(driver);
    let mut session = client(&driver, time);
    let original = session.snapshot();
    let room = session.tree(original.cursor()).unwrap()[0];
    assert_eq!(
        session.replace_tree(original.context, 3, &[room, room]),
        Err(Error::InvalidTree)
    );
    assert_eq!(
        session.room_name(original.cursor(), room.id),
        Ok(Some("Lobby"))
    );
    session.replace_tree(original.context, 4, &[room]).unwrap();
    let replaced = session.snapshot();
    assert_eq!(replaced.tree_revision, original.tree_revision + 1);
    assert_eq!(
        session.room_name(original.cursor(), room.id),
        Err(Error::Stale)
    );
    assert_eq!(session.room_name(replaced.cursor(), room.id), Ok(None));
}

#[test]
fn welcome_ignores_other_connections_even_with_the_same_candidate() {
    let mut tokens = Vec::new();
    for _ in 0..2 {
        let (mut driver, lab, _) = start();
        verify(&mut driver, &lab);
        driver.authenticate(context(), &keys()).unwrap();
        tokens.push(lab.setup.get().unwrap());
    }
    let mut current = Welcome::new(tokens[1]);
    assert_eq!(
        current
            .receive(tokens[0], b"initserver aclid=55")
            .unwrap_err(),
        WelcomeError::Stale
    );
    assert!(matches!(
        current.receive(tokens[1], b"initserver aclid=3"),
        Ok(Step::Admitted(_))
    ));
    assert_eq!(
        current
            .receive(tokens[0], b"notifycliententerview clid=3 ctid=9")
            .unwrap_err(),
        WelcomeError::Stale
    );
    assert_eq!(
        current
            .receive(tokens[1], b"channellistfinished")
            .unwrap_err(),
        WelcomeError::MissingPlacement
    );
}
