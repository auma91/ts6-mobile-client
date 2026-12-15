use super::*;
use crate::login::mute::{Pending, Step as MuteStep};
use ts6_session::{
    chat::wire::ChannelRoute,
    transport::{
        welcome::mute::{InputMuteObservation, MuteBinding},
        QUIT_TIMEOUT_MS,
    },
};

#[test]
fn encrypted_login_observes_self_mute_and_acknowledges_quit_without_roster() {
    let wire = Wire::default();
    let bridge = Bridge {
        wire: &wire,
        issued: Cell::new(None),
        channel: RefCell::new(None),
    };
    let setup = Cell::new(None);
    let queue = RefCell::new(VecDeque::new());
    let handoff = Cell::new(None);
    let (mut driver, keys) = start(Lab {
        peer: binding().peer,
        setup: &setup,
        frames: &queue,
        bridge: Some(&bridge),
        run: Some(|setup, auth: &Authentication| {
            let mut registration = Registration::new(auth, binding()).unwrap();
            assert_eq!(registration.reserve_code().unwrap().get(), 1);
            let mut login = wire.login(setup, auth);
            through_tree(&wire, &mut login, &mut queue.borrow_mut());
            wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
            assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
            assert!(login.settled().unwrap());
            handoff.set(Some((registration, auth.token(), login.finish().unwrap())));
        }),
    });
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(room))) if room == id(4)));
    let mute_binding = MuteBinding::prepare(&mut driver, context()).unwrap();
    let driver = RefCell::new(driver);
    let ready = Driver::ready_with_members(&driver, context(), &keys, Fixed, Fixed, None).unwrap();
    assert!(ready.members.is_none());
    let control = ready.control;
    let admitted = control.snapshot();
    let issued = bridge.issued.get().unwrap();
    assert_eq!(issued, admitted.context);
    assert!(!admitted.view.mic_allowed && !admitted.view.microphone_open);

    let (registration, token, continuation) = handoff.take().unwrap();
    let mute = mute_binding.bind(&driver.borrow(), issued).unwrap();
    let mut pending = Pending::begin(continuation, mute, || Some(control.snapshot())).unwrap();
    assert!(matches!(pending.step(id(6)), Ok(MuteStep::Progress)));
    wire.reads.borrow_mut().push_back(packet(32, 6, &[0, 32]));
    assert!(matches!(pending.step(id(6)), Ok(MuteStep::Progress)));
    wire.command(5, b"notifyclientupdated clid=7 client_input_muted=1");
    let MuteStep::Update(status) = pending.step(id(6)).unwrap() else {
        panic!("expected an authenticated self-mute observation");
    };
    assert!(status.local_mic_closed && status.submitted);
    assert_eq!(
        status.observed,
        Some(InputMuteObservation {
            sequence: id(6),
            muted: true,
        })
    );
    let (continuation, _) = pending.finish().unwrap();
    assert_eq!(continuation.last_sequence(), 6);

    let payloads = Payloads::default();
    let mut chat = Chat::new(&control, payloads.clone());
    let route = ChannelRoute::capture(&mut chat, &control).unwrap();
    assert!(!route.can_send());
    wire.route.set(Some(Route::from_projection(token, route)));
    let channel = registration
        .continue_login(issued, payloads, continuation)
        .unwrap();
    let mut closing = channel.begin_quit(Fixed, QUIT_TIMEOUT_MS).unwrap();
    assert_eq!(wire.writes.borrow().len(), 9);

    wire.sequence.set(Some(id(7)));
    wire.reads.borrow_mut().push_back(packet(33, 6, &[0, 33]));
    assert_eq!(closing.poll_quit(), Poll::Pending);
    assert_eq!(wire.writes.borrow().len(), 9);

    wire.command(6, b"error id=0 msg=ok return_code=2");
    // The matched response confirms acceptance on this connection.
    assert_eq!(closing.poll_quit(), Poll::Ready(Ok(())));
    assert_eq!(control.snapshot(), admitted);
    assert!(wire.reads.borrow().is_empty());

    let writes = wire.writes.borrow();
    let positions: Vec<_> = writes
        .iter()
        .map(|bytes| (u16::from_be_bytes([bytes[8], bytes[9]]), bytes[12]))
        .collect();
    assert_eq!(
        positions,
        [
            (31, 0x22), // clientinit
            (31, 6),
            (32, 6),
            (33, 6),
            (34, 6),
            (35, 6),
            (32, 0x22), // clientupdate
            (36, 6),    // self-mute notification
            (33, 0x22), // clientdisconnect
            (37, 6),    // quit result
        ]
    );
    assert_client_init(&writes[0]);
    assert_eq!(
        client_command(&writes[6], 32),
        b"clientupdate client_input_muted=1 client_input_hardware=0 client_output_hardware=0"
    );
    assert_eq!(
        client_command(&writes[8], 33),
        b"clientdisconnect reasonid=8 reasonmsg=Shutdown return_code=2"
    );
}
