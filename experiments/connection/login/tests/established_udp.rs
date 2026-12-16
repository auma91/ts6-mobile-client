//! Only the ignored tests open loopback sockets, on the coordinator.

use super::*;
use crate::login::udp::UdpPort;
use std::{
    net::{Ipv4Addr, UdpSocket},
    thread,
    time::Instant,
};

#[test]
fn proof_approval_rechecks_live_scope_and_vetoes_foreign_writes() {
    use crate::login::udp::Checks;
    check(|setup, auth| {
        let binding = binding();
        let state = Cell::new(Some(current(binding, auth)));
        let checks = || {
            let sample: Box<dyn FnMut() -> Option<Current>> = Box::new(|| state.get());
            Checks::new(Guard::new(&setup, auth, binding, END, sample).unwrap())
        };
        let mut other = binding.peer;
        other.set_port(1234);
        let mut wrong_peer = checks();
        assert!(wrong_peer.approval(END, Some((&[1], other)))().is_err());
        let mut expired = checks();
        assert!(expired.approval(Duration::from_millis(1), None)().is_err());
        let mut revoked = checks();
        let mut turn = revoked.approval(END, Some((&[1], binding.peer)));
        assert!(turn().is_ok());
        check(|_, foreign| {
            state.set(Some(current(binding, foreign)));
            assert!(turn().is_err());
        });
        state.set(Some(current(binding, auth)));
        assert!(turn().is_err());
    });
}

#[test]
fn short_ack_yields_progress_then_the_next_command_authenticates() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut transport = wire.session(setup, auth).transport;
        let short = packet(31, 6, &[0]);
        assert_eq!(short.len(), 12);
        wire.reads.borrow_mut().push_back(short);
        wire.command(0, INIT);
        assert!(matches!(
            transport.step(binding()),
            Ok(established::Step::Progress)
        ));
        assert!(wire.writes.borrow().is_empty());
        let Ok(established::Step::Command(body)) = transport.step(binding()) else {
            panic!("expected authenticated command after malformed ACK");
        };
        assert_eq!(body.as_bytes(), INIT);
        assert_eq!(wire.writes.borrow().len(), 1);
        assert_eq!(client_packet(&wire.writes.borrow()[0], 31, 0, 6), [0, 31]);
    });
}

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
                .with_channel(&wire.route, |bytes| {
                    let (original, ingress) = evidence.take()?;
                    (original == bytes).then_some(ingress)
                });
            let session = Session {
                transport: Established::new(frames(0), binding, END, port).unwrap(),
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
            let mut framing = frames(1);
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
            assert!(port
                .send_to(sealed[0].as_bytes(), binding.peer, END)
                .is_err());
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
        assert!(port.send_to(b"test", local, END).is_err());
        quiet(&server);
        for (size, capacity) in [(501, 501), (800, 501), (500, 499)] {
            let mut buf = [0; 501];
            assert_eq!(server.send(&vec![1; size]).unwrap(), size);
            wait(|| match port.recv_from(&mut buf[..capacity], END) {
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
fn expiry_during_final_authority_sample_prevents_the_write() {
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
        let published = Cell::new(Some(route));
        let mut port = UdpPort::new(socket, local, &setup, auth, binding, END, || {
            if armed.get() {
                live.set(Current {
                    now: END,
                    ..live.get()
                });
            }
            Some(live.get())
        })
        .unwrap()
        .with_channel(&published, |_| None);
        assert!(port.route().is_some());
        armed.set(true);
        let mut framing = frames(1);
        let sealed = framing.seal_command(b"test").unwrap();
        assert!(port
            .send_to(sealed[0].as_bytes(), binding.peer, END)
            .is_err());
        assert_eq!(live.get().now, END);
        quiet(&server);
        assert!(port.sample().is_none());
    });
}

// Arm faults only after Checked has delegated the operation. No reliance on
// the number of registration, framing or scheduling samples before that point.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Idle,
    Read,
    Command,
    Ack,
}

struct Edge<'a> {
    udp: UdpPort<'a>,
    operation: &'a Cell<Operation>,
}

impl Port for Edge<'_> {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        self.udp.sample()
    }

    fn recv_from(&mut self, buf: &mut [u8], cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
        self.operation.set(Operation::Read);
        let result = self.udp.recv_from(buf, cutoff);
        self.operation.set(Operation::Idle);
        result
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, cutoff: Duration) -> io::Result<usize> {
        self.operation.set(if channel::is_command(bytes)? {
            Operation::Command
        } else {
            Operation::Ack
        });
        let result = self.udp.send_to(bytes, peer, cutoff);
        self.operation.set(Operation::Idle);
        result
    }
}

impl ChannelPort for Edge<'_> {
    fn install_guard(&mut self, guard: channel::ChannelGuard) {
        self.udp.install_guard(guard);
    }
    fn route(&mut self) -> Option<Route> {
        self.udp.route()
    }
    fn ingress(&mut self) -> Option<Ingress> {
        self.udp.ingress()
    }
}

struct Submit<F>(F);

impl<F: FnMut(Command) -> Result<(), ControlError>> ts6_session::ports::Transport for Submit<F> {
    fn enqueue(&mut self, command: Command) -> Result<(), ControlError> {
        (self.0)(command)
    }
    fn complete(&mut self, _: Context, _: NonZeroU64) {}
    fn cancel(&mut self, _: Context, _: NonZeroU64) {}
    fn disconnect(&mut self, _: Context) {}
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn final_chat_write_rechecks_request_and_permission() {
    for fault in [
        "cancel before write",
        "withdraw route",
        "drop in current",
        "lose permission",
    ] {
        channel_edge(fault);
    }
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn closing_cutoff_blocks_quit_and_ack_but_permission_loss_allows_both() {
    for fault in ["late quit", "late ack", "listen only"] {
        channel_edge(fault);
    }
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn quit_denial_survives_session_expiry_only_with_live_authority() {
    for fault in [
        "expire on read",
        "expire after ack",
        "cancel after ack",
        "rebind after ack",
    ] {
        channel_edge(fault);
    }
}

#[test]
#[ignore = "coordinator only: opens IPv4 loopback sockets"]
fn final_receipt_cutoff_prevents_a_late_notification_ack() {
    channel_edge("retry cutoff");
}

fn channel_edge(fault: &str) {
    use ts6_session::{control::Control, ports::mock::MockKey};
    use Operation::*;

    let (socket, server, binding) = pair();
    let local = socket.local_addr().unwrap();
    with_verified_peer(binding.peer, |setup, auth| {
        let live = Cell::new(Some(current(binding, auth)));
        let operation = Cell::new(Idle);
        let request = Cell::new(None);
        let route = Cell::new(None);
        let samples = Cell::new(0);
        let (listener, reply, original, set_time);
        let slot = RefCell::new(None::<Channel<Edge<'_>>>);
        let sink = Submit(|command| {
            let sent = slot
                .borrow_mut()
                .as_mut()
                .unwrap()
                .send(command, route.get())?;
            request.set(Some(sent));
            Ok(())
        });
        let keys = MockKey {
            server: id(1),
            identity: id(2),
            locked: false,
        };
        let mut control = Control::ready(context(), id(4), &keys, sink, Fixed, Fixed).unwrap();
        let payloads = Payloads::default();
        let mut chat = Chat::new(&control, payloads.clone());
        listener = Route::capture(auth.token(), &mut chat, &control).unwrap();
        let scope = chat.sync(&control).unwrap();
        chat.replace_membership(
            &control,
            scope,
            id(1),
            Membership {
                local: id(7),
                peers: &[],
                send_server: Capability::Unknown,
                send_channel: Capability::Available(Evidence::Synthetic),
            },
        )
        .unwrap();
        let sender = Route::capture(auth.token(), &mut chat, &control).unwrap();
        assert!(listener != sender && listener.same_placement(sender));
        route.set(Some(sender));
        reply = if fault == "retry cutoff" {
            packet(31, 0x22, b"notifytextmessage msg=test")
        } else if matches!(fault, "late ack" | "listen only") {
            packet(31, 0x22, b"error id=0 msg=ok return_code=1")
        } else {
            packet(31, 0x22, b"error id=2568 msg=denied return_code=1")
        };
        original = Cell::new(Some(Ingress {
            route: sender,
            sequence: id(4),
            chat_sequence: id(2),
            stamp: None,
        }));
        set_time = |now| {
            live.set(Some(Current {
                now,
                ..live.get().unwrap()
            }))
        };
        let udp = UdpPort::new(socket, local, &setup, auth, binding, END, || {
            // One current sample immediately before each syscall and one after.
            // The published route is read only after the sampler has returned.
            if matches!(operation.get(), Command | Ack) {
                samples.set(samples.get() + 1);
            }
            match (operation.get(), samples.get(), fault) {
                (Command, 1, "cancel before write") => live.set(None),
                (Command, 1, "withdraw route") => route.set(None),
                (Command, 1, "drop in current") => drop(request.take()),
                (Command, 1, "lose permission") => route.set(Some(listener)),
                (Command, 1, "late quit") | (Ack, 1, "late ack") => {
                    set_time(Duration::from_millis(10))
                }
                (Read | Command | Ack, _, "listen only") => route.set(Some(listener)),
                (Ack, 2, "expire after ack") => set_time(END),
                (Ack, 1, "retry cutoff") => set_time(Duration::from_millis(751)),
                (Ack, 2, "cancel after ack") => live.set(None),
                (Ack, 2, "rebind after ack") => {
                    let mut changed = live.get().unwrap();
                    changed.binding.session += 1;
                    changed.now = END;
                    live.set(Some(changed));
                }
                _ => {}
            }
            live.get()
        })
        .unwrap()
        .with_channel(&route, |bytes| {
            assert!(bytes == reply);
            if fault == "expire on read" {
                set_time(END);
            }
            original.take()
        });
        let channel = Registration::new(auth, binding)
            .unwrap()
            .open(
                control.snapshot().context,
                id(3),
                payloads,
                frames(1),
                END,
                Edge {
                    udp,
                    operation: &operation,
                },
            )
            .unwrap();
        if matches!(
            fault,
            "cancel before write" | "withdraw route" | "drop in current" | "lose permission"
        ) {
            slot.replace(Some(channel));
            let draft = chat
                .draft(&control, scope, Target::Channel(id(4)), "pending")
                .unwrap();
            chat.send(&mut control, draft, id(1)).unwrap();
            assert!(slot.take().unwrap().step().is_err());
            assert_eq!(request.take().is_some(), fault != "drop in current");
            quiet(&server);
            return;
        }
        if fault == "retry cutoff" {
            slot.replace(Some(channel));
            let draft = chat
                .draft(&control, scope, Target::Channel(id(4)), "pending")
                .unwrap();
            chat.send(&mut control, draft, id(1)).unwrap();
            let mut channel = slot.take().unwrap();
            for ms in [1, 251, 501] {
                set_time(Duration::from_millis(ms));
                assert!(matches!(channel.step(), Ok(channel::Step::Progress)));
                assert_eq!(read(&server)[12], 0x22);
            }
            set_time(Duration::from_millis(750));
            samples.set(0);
            assert_eq!(server.send(&reply).unwrap(), reply.len());
            let error = wait(|| match channel.step() {
                Ok(channel::Step::IdleUntil(_)) => None,
                Err(error) => Some(error),
                _ => panic!("notification crossed the retry deadline"),
            });
            assert_eq!(error, established::Error::RetryLimit);
            assert_eq!(live.get().unwrap().now, Duration::from_millis(751));
            quiet(&server);
            return;
        }
        let closing = channel.begin_quit(Fixed, 10);
        if fault == "late quit" {
            assert_eq!(closing.err(), Some(Failure::Timeout));
            quiet(&server);
            return;
        }
        let mut closing = closing.unwrap();
        assert_eq!(read(&server)[12], 0x22);
        samples.set(0);
        assert_eq!(server.send(&reply).unwrap(), reply.len());
        let result = wait(|| match closing.poll_quit() {
            Poll::Ready(result) => Some(result),
            Poll::Pending => None,
        });
        let expected = match fault {
            "listen only" => Ok(()),
            "late ack" => Err(Failure::Timeout),
            "cancel after ack" | "rebind after ack" => Err(Failure::Lost),
            _ => Err(Failure::Protocol),
        };
        assert_eq!(result, expected, "{fault}");
        if matches!(fault, "late ack" | "expire on read") {
            quiet(&server);
        } else {
            assert_eq!(read(&server)[12], 6);
        }
    });
}
