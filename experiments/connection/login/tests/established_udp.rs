//! Coordinator only. All endpoints and all wire material are synthetic.

use super::*;
use crate::login::udp::UdpPort;
use std::{
    net::{Ipv4Addr, UdpSocket},
    thread,
    time::Instant,
};

fn pair() -> (UdpSocket, UdpSocket, Binding) {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let peer = server.local_addr().unwrap();
    client.connect(peer).unwrap();
    server.connect(client.local_addr().unwrap()).unwrap();
    server.set_nonblocking(true).unwrap();
    (client, server, Binding { peer, ..binding() })
}

fn current(binding: Binding, auth: &Authentication) -> Current {
    Current {
        binding,
        context: auth.context(),
        token: auth.token(),
        fingerprint: PeerFingerprint::new([5; 32]),
        now: Duration::from_millis(1),
    }
}

// The fixture clock is fixed. Bound each OS wait separately.
fn wait<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(start.elapsed() < END, "loopback stalled");
        thread::sleep(Duration::from_millis(1));
    }
}

fn read(server: &UdpSocket) -> Vec<u8> {
    let mut buf = [0; 501];
    wait(|| match server.recv(&mut buf) {
        Ok(n) => Some(buf[..n].to_vec()),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
        Err(_) => panic!("fixture read failed"),
    })
}

fn deliver(
    server: &UdpSocket,
    login: &mut Login<UdpPort<'_>, impl FnMut() -> Option<Current>>,
    sequence: u64,
    bytes: &[u8],
) -> Step {
    assert_eq!(server.send(bytes).unwrap(), bytes.len());
    wait(|| match login.step(id(sequence)).unwrap() {
        Step::IdleUntil(_) => None,
        step => Some(step),
    })
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn encrypted_login_receipt_and_original_channel_ingress() {
    let (socket, server, binding) = pair();
    let local = socket.local_addr().unwrap();
    let setup = Cell::new(None);
    let queue = RefCell::new(VecDeque::new());
    let wire = Wire::default();
    let bridge = Bridge {
        wire: &wire,
        issued: Cell::new(None),
        channel: RefCell::new(None),
    };
    let evidence = Cell::<Option<(Vec<u8>, Ingress)>>::new(None);
    let continuation = Cell::new(None);
    let (mut driver, keys) = start(Lab {
        peer: binding.peer,
        setup: &setup,
        frames: &queue,
        bridge: Some(&bridge),
        run: Some(|setup: SetupBinding, auth: &Authentication| {
            wire.live.set(Some(current(binding, auth)));
            let sample = || wire.live.get();
            let port = UdpPort::new(socket, local, &setup, auth, binding, END, sample)
                .unwrap()
                .with_channel(
                    || wire.route.get(),
                    |bytes| {
                        let (original, ingress) = evidence.take()?;
                        (original == bytes).then_some(ingress)
                    },
                );
            let session = Session {
                transport: Established::new(frames(), binding, END, port).unwrap(),
                setup,
                binding,
                deadline: END,
            };
            let mut login = Login::start(
                session,
                auth,
                &build(),
                "test",
                sample,
                |setup, build, hardware| {
                    setup.matches(auth.token())
                        && build.version() == "Synthetic"
                        && hardware == "test"
                },
                input,
            )
            .unwrap();
            assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
            assert_client_init(&read(&server));
            let receipt = packet(31, 6, &[0, 31]);
            assert!(matches!(
                deliver(&server, &mut login, 1, &receipt),
                Step::Progress
            ));
            assert!(matches!(login.step(id(1)), Ok(Step::IdleUntil(END))));
            assert!(!login.settled().unwrap());
            for (i, body) in [INIT, ROOM, SELF, b"channellistfinished"]
                .into_iter()
                .enumerate()
            {
                let command = packet(31 + i as u16, 0x22, body);
                match deliver(&server, &mut login, 1 + i as u64, &command) {
                    Step::Frame(frame) => queue.borrow_mut().push_back(frame),
                    Step::Collecting => {}
                    _ => panic!("unexpected welcome turn"),
                }
                assert_eq!(read(&server).len(), 15);
            }
            assert!(login.settled().unwrap());
            continuation.set(Some((
                Registration::new(auth, binding).unwrap(),
                login.finish().unwrap(),
            )));
        }),
    });
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(room))) if room == id(4)));
    let driver = RefCell::new(driver);
    let control = Driver::ready(&driver, context(), &keys, Fixed, Fixed).unwrap();
    let payloads = Payloads::default();
    let mut chat = Chat::new(&control, payloads.clone());
    let route = Route::capture(wire.live.get().unwrap().token, &mut chat, &control).unwrap();
    wire.route.set(Some(route));
    // Queue an exact welcome retry with a foreign setup's evidence before
    // handoff. Retagging it at dequeue would elicit the cached ACK.
    let delayed = packet(34, 0x22, b"channellistfinished");
    let origin = Ingress {
        route,
        sequence: id(8),
        chat_sequence: id(2),
        stamp: None,
    };
    check(|_, other| {
        let stale = Route::capture(other.token(), &mut chat, &control).unwrap();
        evidence.set(Some((
            delayed.clone(),
            Ingress {
                route: stale,
                ..origin
            },
        )));
    });
    assert_eq!(server.send(&delayed).unwrap(), delayed.len());
    let (registration, login) = continuation.take().unwrap();
    let mut channel = registration
        .continue_login(bridge.issued.get().unwrap(), payloads, login)
        .unwrap();
    wait(|| match channel.step().unwrap() {
        channel::Step::IdleUntil(_) => None,
        channel::Step::Progress => Some(()),
        _ => panic!("retagged delayed datagram"),
    });
    quiet(&server);
    let notice = packet(35, 0x22, b"notifytextmessage msg=test");
    evidence.set(Some((notice.clone(), origin)));
    assert_eq!(server.send(&notice).unwrap(), notice.len());
    wait(|| match channel.step().unwrap() {
        channel::Step::IdleUntil(_) => None,
        channel::Step::Notification(event) => {
            assert_eq!(event.sequence(), id(8));
            Some(())
        }
        _ => panic!("missing notification"),
    });
    assert_eq!(read(&server).len(), 15);
    // Exact duplicate, still on a live placement, but no second ingress witness.
    assert_eq!(server.send(&notice).unwrap(), notice.len());
    wait(|| match channel.step() {
        Ok(channel::Step::IdleUntil(_)) => None,
        Err(established::Error::Io) => Some(()),
        _ => panic!("reused ingress evidence"),
    });
    assert_eq!(channel.step().err(), Some(established::Error::Closed));
}

fn quiet(server: &UdpSocket) {
    assert_eq!(
        server.recv(&mut [0; 501]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn withdrawal_scope_and_clock_changes_block_even_a_previously_checked_write() {
    for fault in [
        "cancel",
        "session",
        "fingerprint",
        "peer",
        "reverse",
        "deadline",
    ] {
        let (socket, server, binding) = pair();
        with_verified_peer(binding.peer, |setup, auth| {
            let original = current(binding, auth);
            let live = Cell::new(Some(original));
            let local = socket.local_addr().unwrap();
            let mut port =
                UdpPort::new(socket, local, &setup, auth, binding, END, || live.get()).unwrap();
            let mut framing = frames();
            let sealed = framing.seal_command(b"test").unwrap();
            assert!(port.sample().is_some());
            let mut changed = original;
            match fault {
                "session" => changed.binding.session += 1,
                "fingerprint" => changed.fingerprint = PeerFingerprint::new([6; 32]),
                "peer" => changed.binding.peer = local,
                "reverse" => changed.now = Duration::ZERO,
                "deadline" => changed.now = END,
                _ => {}
            }
            live.set((fault != "cancel").then_some(changed));
            assert!(port.send_to(sealed[0].as_bytes(), binding.peer).is_err());
            live.set(Some(original));
            assert!(port.sample().is_none());
            quiet(&server);
        });
    }
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn refuses_foreign_destinations_and_truncated_input() {
    let (socket, server, binding) = pair();
    let local = socket.local_addr().unwrap();
    let remote = Binding {
        peer: ([192, 0, 2, 1], 9987).into(),
        ..binding
    };
    with_verified_peer(remote.peer, |setup, auth| {
        let (other, _peer, _) = pair();
        let addr = other.local_addr().unwrap();
        let result = UdpPort::new(other, addr, &setup, auth, remote, END, || {
            panic!("remote setup")
        });
        assert_eq!(result.err(), Some(Error::Stale));
    });
    with_verified_peer(binding.peer, |setup, auth| {
        let sample = || Some(current(binding, auth));
        let unconnected = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = unconnected.local_addr().unwrap();
        let result = UdpPort::new(unconnected, addr, &setup, auth, binding, END, sample);
        assert_eq!(result.err(), Some(Error::Stale));
        let (other, _peer, _) = pair();
        let addr = other.local_addr().unwrap();
        let result = UdpPort::new(other, addr, &setup, auth, binding, END, sample);
        assert_eq!(result.err(), Some(Error::Stale));
        let mut port = UdpPort::new(socket, local, &setup, auth, binding, END, sample).unwrap();
        assert!(port.send_to(b"test", local).is_err());
        quiet(&server);
        for (size, capacity) in [(501, 501), (800, 501), (500, 499)] {
            let mut buf = [0; 501];
            assert_eq!(server.send(&vec![1; size]).unwrap(), size);
            wait(|| match port.recv_from(&mut buf[..capacity]) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
                Err(_) => Some(()),
                Ok(_) => panic!("released a truncated packet"),
            });
            assert!(buf.iter().all(|&b| b == 0));
        }
    });
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn expiry_during_route_check_prevents_the_write() {
    use ts6_session::{
        control::Control,
        ports::mock::{FakeClock, MockAudio, MockKey, MockTransport},
    };

    let (socket, server, binding) = pair();
    with_verified_peer(binding.peer, |setup, auth| {
        let keys = MockKey {
            server: id(1),
            identity: id(2),
            locked: false,
        };
        let control = Control::ready(
            context(),
            id(4),
            &keys,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .unwrap();
        let mut chat = Chat::new(&control, Payloads::default());
        let route = Route::capture(auth.token(), &mut chat, &control).unwrap();
        let local = socket.local_addr().unwrap();
        let live = Cell::new(current(binding, auth));
        let armed = Cell::new(false);
        let mut port = UdpPort::new(socket, local, &setup, auth, binding, END, || {
            Some(live.get())
        })
        .unwrap()
        .with_channel(
            || {
                if armed.get() {
                    live.set(Current {
                        now: END,
                        ..live.get()
                    });
                }
                Some(route)
            },
            |_| None,
        );
        assert!(port.route().is_some());
        armed.set(true);
        let mut framing = frames();
        let sealed = framing.seal_command(b"test").unwrap();
        assert!(port.send_to(sealed[0].as_bytes(), binding.peer).is_err());
        assert_eq!(live.get().now, END);
        quiet(&server);
        assert!(port.sample().is_none());
    });
}
