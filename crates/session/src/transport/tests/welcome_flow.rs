use super::*;
use crate::transport::welcome::{Error as WelcomeError, Step, Welcome};

fn authenticating() -> (TestDriver, Rc<Lab>, Time) {
    let (mut driver, lab, time) = start();
    verify(&mut driver, &lab);
    driver.authenticate(context(), &keys()).unwrap();
    (driver, lab, time)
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
