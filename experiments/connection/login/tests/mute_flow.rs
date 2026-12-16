use super::*;
use crate::login::mute::{Error as MuteError, Pending, Step as MuteStep};
use ts6_session::transport::welcome::mute::MuteBinding;

#[test]
fn post_welcome_update_keeps_encrypted_transport_and_requires_own_flag() {
    for case in [
        "own",
        "other",
        "withdraw",
        "early",
        "unexpected",
        "gap",
        "second decoder",
    ] {
        let wire = Wire::default();
        let queue = RefCell::new(VecDeque::new());
        let setup = Cell::new(None);
        let pending = Cell::new(None);
        let (mut driver, keys) = start(Lab {
            peer: binding().peer,
            setup: &setup,
            frames: &queue,
            bridge: None,
            run: Some(|setup, auth: &Authentication| {
                let mut login = wire.login(setup, auth);
                through_tree(&wire, &mut login, &mut queue.borrow_mut());
                wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
                assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
                assert!(login.settled().unwrap());
                if case == "second decoder" {
                    let mut other = Welcome::with_members(auth.token());
                    for (index, line) in [
                        b"initserver aclid=8".as_slice(),
                        ROOM,
                        SELF,
                        OTHER,
                        b"channellistfinished",
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let step = other
                            .receive_ordered(auth.token(), id(index as u64 + 1), line)
                            .unwrap();
                        if index == 4 {
                            queue.borrow_mut().back_mut().unwrap().incoming =
                                step.incoming().unwrap();
                        }
                    }
                }
                pending.set(Some(login.finish().unwrap()));
            }),
        });
        assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
        assert!(matches!(driver.poll(), Some((_, Event::Ready(_)))));
        let slot = MuteBinding::prepare(&mut driver, context()).unwrap();
        let driver = RefCell::new(driver);
        let ready = Driver::ready(&driver, context(), &keys, Fixed, Fixed).unwrap();
        let mute = slot
            .bind(&driver.borrow(), ready.snapshot().context)
            .unwrap();
        let current = Cell::new(true);
        let update = Pending::begin(pending.take().unwrap(), mute, || {
            current.get().then(|| ready.snapshot())
        });
        if case == "second decoder" {
            assert!(matches!(update, Err(MuteError::Unsettled)));
            continue;
        }
        let mut update = update.unwrap();
        let own = b"notifyclientupdated clid=7 client_input_muted=1";
        let before = wire.writes.borrow().len();
        match case {
            "early" => wire.command(5, own),
            "withdraw" => current.set(false),
            _ => {}
        }
        if matches!(case, "withdraw" | "early" | "gap") {
            let next = id(if case == "gap" { 7 } else { 6 });
            assert!(update.step(next).is_err());
            assert!(matches!(update.step(next), Err(MuteError::Closed)));
            assert_eq!(wire.writes.borrow().len(), before);
            continue;
        }
        assert!(matches!(update.step(id(6)), Ok(MuteStep::Progress)));
        assert_eq!(
            client_packet(&wire.writes.borrow()[before], 32, 7, 0x22),
            b"clientupdate client_input_muted=1 client_input_hardware=0 client_output_hardware=0"
        );
        wire.reads.borrow_mut().push_back(packet(32, 6, &[0, 32]));
        assert!(matches!(update.step(id(6)), Ok(MuteStep::Progress)));
        if case == "unexpected" {
            wire.command(5, b"notifyclientleftview clid=7");
            assert!(matches!(
                update.step(id(6)),
                Err(MuteError::UnexpectedCommand)
            ));
            continue;
        }
        wire.command(
            5,
            if case == "own" {
                own
            } else {
                b"notifyclientupdated clid=8 client_input_muted=1"
            },
        );
        let MuteStep::Update(status) = update.step(id(6)).unwrap() else {
            panic!()
        };
        assert!(status.local_mic_closed && status.submitted);
        assert_eq!(
            status.observed.is_some_and(|flag| flag.muted),
            case == "own"
        );
        if case == "own" {
            let (continuation, _) = update.finish().unwrap();
            assert_eq!(continuation.last_sequence(), 6);
        } else {
            assert!(matches!(update.finish(), Err(MuteError::Unsettled)));
        }
    }
}
