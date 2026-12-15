use super::*;
use crate::transport::welcome::{Error as WelcomeError, Step, Welcome};

#[test]
fn welcome_uses_own_id_and_complete_tree_before_muted_handoff() {
    let (mut driver, lab, time) = start();
    verify(&mut driver, &lab);
    driver.authenticate(context()).unwrap();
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
    let Step::Complete(view) = finished else {
        panic!("missing server view")
    };
    let driver = RefCell::new(driver);
    let mut session = client(&driver, time);
    let scope = session.snapshot().context;
    session.replace_tree(scope, 3, view.rooms()).unwrap();
    let snapshot = session.snapshot();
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
    assert_eq!(view.name(id(23)), Some("Night Shift"));
    assert!(lab.sent.get().is_none());
}

#[test]
fn welcome_ignores_other_connections_even_with_the_same_candidate() {
    let mut tokens = Vec::new();
    for _ in 0..2 {
        let (mut driver, lab, _) = start();
        verify(&mut driver, &lab);
        driver.authenticate(context()).unwrap();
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
        Ok(Step::Admitted)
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
