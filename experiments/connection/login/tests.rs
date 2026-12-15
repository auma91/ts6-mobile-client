use super::*;
use aes::Aes128;
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use std::{cell::Cell, collections::VecDeque, io, net::SocketAddr, task::Poll};
use ts6_command_frames::{acks::CommandsWithAcks, Position};
use ts6_session::{
    control::{AudioCapture, Command, Error as ControlError},
    ports::{AudioSource, Clock, KeyPort},
    transport::{
        init1::MobileOs, Attempt, AuthenticatedPeer, Backend, Driver, Event, Failure, FailureOrigin,
        Incoming, KeyRequest, VerifiedPeer,
    },
};

const START: Position = Position {
    generation: 7,
    packet_id: 31,
};
const END: Duration = Duration::from_secs(3);

fn frames() -> CommandsWithAcks {
    CommandsWithAcks::new([42; 64].into(), 1, START, START, START, START)
}

// SHA-256([0x30, type nibble] || 7u32.to_be_bytes() || [42; 64]).
// Fixed server-side Command and ACK vectors for this synthetic generation.
fn packet(id: u16, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut digest = match kind {
        0x22 => [
            80, 212, 238, 165, 4, 160, 16, 204, 96, 43, 14, 230, 154, 36, 165, 66, 139, 114,
            187, 232, 101, 169, 46, 77, 252, 5, 205, 177, 98, 145, 41, 31,
        ],
        6 => [
            107, 204, 112, 195, 65, 108, 104, 106, 198, 198, 182, 58, 6, 210, 60, 97, 236, 72,
            239, 49, 160, 30, 41, 66, 24, 219, 123, 146, 114, 6, 218, 67,
        ],
        _ => unreachable!(),
    };
    let [hi, lo] = id.to_be_bytes();
    digest[0] ^= hi;
    digest[1] ^= lo;
    let cipher = Eax::<Aes128, U8>::new_from_slice(&digest[..16]).unwrap();
    let header = [hi, lo, kind];
    let mut body = payload.to_vec();
    let tag = cipher
        .encrypt_in_place_detached((&digest[16..]).into(), &header, &mut body)
        .unwrap();
    [tag.as_slice(), &header, &body].concat()
}

fn assert_client_init(bytes: &[u8]) {
    // Same fixture in the client direction (0x31), first Command position.
    let mut digest = [
        250, 214, 205, 180, 62, 84, 170, 36, 56, 122, 177, 29, 139, 48, 200, 145, 174, 157, 247,
        196, 114, 103, 137, 192, 58, 132, 118, 203, 245, 224, 162, 214,
    ];
    let (tag, packet) = bytes.split_at(8);
    let (header, ciphertext) = packet.split_at(5);
    assert_eq!(header, &[0, 31, 0, 1, 0x22]);
    digest[1] ^= header[1];
    let cipher = Eax::<Aes128, U8>::new_from_slice(&digest[..16]).unwrap();
    let mut body = ciphertext.to_vec();
    cipher
        .decrypt_in_place_detached((&digest[16..]).into(), header, &mut body, tag.into())
        .unwrap();
    let command = std::str::from_utf8(&body).unwrap();
    assert!(command.starts_with(r"clientinit client_nickname=Synthetic\stest "));
    assert!(command.contains(" client_input_hardware=0 "));
    assert!(command.contains(" client_key_offset=17 "));
    assert!(command.ends_with(" hwid=test"));
}

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

fn context() -> Context {
    Context::new(id(1), id(2), id(3))
}

fn binding() -> Binding {
    Binding {
        session: 19,
        epoch: 3,
        peer: ([192, 0, 2, 1], 9987).into(),
    }
}

fn build() -> ClientBuild<'static> {
    ClientBuild::new(MobileOs::Android, "Synthetic", &[42; 64], 1).unwrap()
}

fn input(auth: &Authentication) -> Result<ClientInput<'static>, client_init::Error> {
    assert_eq!(auth.handle(), id(9));
    Ok(ClientInput {
        nickname: "Synthetic test",
        output_hardware: false,
        default_channel: "",
        server_password: None,
        metadata: "",
        key_offset: 17,
        phonetic_nickname: "",
    })
}

#[derive(Default)]
struct Wire {
    live: Cell<Option<Current>>,
    reads: RefCell<VecDeque<Vec<u8>>>,
    writes: RefCell<Vec<Vec<u8>>>,
    cancel_on_receive: Cell<bool>,
}

impl Wire {
    fn session(&self, setup: SetupBinding, auth: &Authentication) -> Session<&Self> {
        self.live.set(Some(Current {
            binding: binding(),
            context: context(),
            token: auth.token(),
            fingerprint: PeerFingerprint::new([5; 32]),
            now: Duration::from_millis(1),
            client_init_sent: false,
        }));
        Session {
            setup,
            transport: Established::new(frames(), binding(), END, self).unwrap(),
            binding: binding(),
            deadline: END,
        }
    }

    fn login(
        &self,
        setup: SetupBinding,
        auth: &Authentication,
    ) -> Login<&Self, impl FnMut() -> Option<Current> + '_> {
        Login::start(
            self.session(setup, auth),
            auth,
            &build(),
            "test",
            || self.live.get(),
            |setup, build, hardware| {
                setup.matches(auth.token())
                    && build.version() == "Synthetic"
                    && hardware == "test"
            },
            input,
        )
        .unwrap()
    }

    fn command(&self, offset: u16, body: &[u8]) {
        self.reads
            .borrow_mut()
            .push_back(packet(START.packet_id + offset, 0x22, body));
    }
}

impl Port for &Wire {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        self.live.get().map(|live| (live.binding, live.now))
    }

    fn recv_from(&mut self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        if self.cancel_on_receive.get() {
            self.live.set(None);
        }
        let bytes = self
            .reads
            .borrow_mut()
            .pop_front()
            .ok_or(io::ErrorKind::WouldBlock)?;
        buf[..bytes.len()].copy_from_slice(&bytes);
        Ok((bytes.len(), binding().peer))
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr) -> io::Result<usize> {
        assert_eq!(peer, binding().peer);
        self.writes.borrow_mut().push(bytes.to_vec());
        // The short fixture fits one ordinary Command. ACKs never qualify.
        if bytes[12] == 0x22 {
            let mut live = self.live.get().unwrap();
            live.client_init_sent = true;
            self.live.set(Some(live));
        }
        Ok(bytes.len())
    }
}

struct Keys(VerifiedPeer);

impl KeyPort for Keys {
    fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, ControlError> {
        Err(ControlError::Unverified)
    }

    fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
        self.0.matches(token).then_some(()).ok_or(Failure::Stale)
    }

    fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, ControlError> {
        request
            .matches(&self.0)
            .then_some(id(9))
            .ok_or(ControlError::Unverified)
    }
}

struct Fixed;

impl Clock for Fixed {
    fn now_ms(&self) -> u64 {
        0
    }
}

impl AudioSource for Fixed {
    fn start(&mut self, _: AudioCapture) -> Result<(), ControlError> {
        panic!("capture must remain closed")
    }

    fn stop_and_purge(&mut self) {}
}

// Use the real Driver to issue opaque evidence even for identical candidates.
struct Lab<'a, F> {
    setup: &'a Cell<Option<SetupBinding>>,
    frames: &'a RefCell<VecDeque<Frame>>,
    run: Option<F>,
}

impl<F: FnOnce(SetupBinding, &Authentication)> Backend for Lab<'_, F> {
    type Resolution = Attempt;
    type Connection = ();
    type Request = ();

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(&mut self, op: &mut Attempt) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*op, binding().peer)))
    }

    fn acquire(&mut self, epoch: NonZeroU64, endpoint: SocketAddr) -> Result<(), Failure> {
        assert_eq!((epoch, endpoint), (context().epoch, binding().peer));
        Ok(())
    }

    fn poll_peer(&mut self, _: &mut ()) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: context().epoch,
            server: context().server,
            endpoint: binding().peer,
            fingerprint: PeerFingerprint::new([5; 32]),
        }))
    }

    fn authenticate(&mut self, _: &mut (), auth: &Authentication) -> Result<(), Failure> {
        self.run.take().unwrap()(self.setup.take().unwrap(), auth);
        Ok(())
    }

    fn bind_context(&mut self, _: &mut (), _: Context) {}

    fn poll_frame(&mut self, _: &mut ()) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        self.frames
            .borrow_mut()
            .pop_front()
            .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }

    fn send(&mut self, _: &mut (), _: Command) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    fn quit(&mut self, _: &mut (), _: u64) -> Result<(), Failure> {
        Ok(())
    }

    fn poll_quit(&mut self, _: &mut ()) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

fn authenticated(
    run: impl FnOnce(
        SetupBinding,
        &Authentication,
        &mut VecDeque<Frame>,
    ) -> Option<members::Completed>,
) {
    let setup = Cell::new(None);
    let queue = RefCell::new(VecDeque::new());
    let members = Cell::new(None);
    let lab = Lab {
        setup: &setup,
        frames: &queue,
        run: Some(|setup, auth: &Authentication| {
            members.set(run(setup, auth, &mut queue.borrow_mut()));
        }),
    };
    let mut driver = Driver::new(lab, Fixed);
    driver.start(context(), None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(context(), binding().peer).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    let mut peer = driver.take_verified_peer(context()).unwrap();
    setup.set(peer.take_client_init_binding());
    let keys = Keys(peer);
    driver.authenticate(context(), &keys).unwrap();
    if queue.borrow().is_empty() {
        assert!(driver.poll().is_none());
        return;
    }
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(room))) if room == id(4)));
    let driver = RefCell::new(driver);
    let completed = members.take();
    let has_members = completed.is_some();
    let ready =
        Driver::ready_with_members(&driver, context(), &keys, Fixed, Fixed, completed).unwrap();
    assert_eq!(ready.members.is_some(), has_members);
    assert!(!ready.control.snapshot().view.microphone_open);
}

fn check(run: impl FnOnce(SetupBinding, &Authentication)) {
    authenticated(|setup, auth, _| {
        run(setup, auth);
        None
    });
}

#[test]
fn stale_setup_and_foreign_transport_never_reach_input() {
    check(|foreign, other_auth| {
        for swap_session in [false, true] {
            check(|setup, auth| {
                let wire = Wire::default();
                let mut session = wire.session(setup, auth);
                let mut live = wire.live.get().unwrap();
                if swap_session {
                    // Even matching caller labels cannot retarget this owner.
                    session.binding.session += 1;
                    live.binding = session.binding;
                } else {
                    live.token = other_auth.token();
                }
                let result = Login::start(
                    session,
                    auth,
                    &build(),
                    "test",
                    || Some(live),
                    |_, _, _| true,
                    |_| panic!("foreign owner"),
                );
                let expected = if swap_session {
                    Error::Transport(established::Error::Stale)
                } else {
                    Error::Stale
                };
                assert_eq!(result.err(), Some(expected));
                assert!(wire.writes.borrow().is_empty());
            });
        }
        check(|_, auth| {
            let wire = Wire::default();
            let result = Login::start(
                wire.session(foreign, auth),
                auth,
                &build(),
                "test",
                || wire.live.get(),
                |_, _, _| panic!("foreign setup"),
                |_| panic!("foreign setup"),
            );
            assert_eq!(result.err(), Some(Error::Stale));
        });
    });
}

#[test]
fn occupied_or_expired_transport_blocks_input_even_with_matching_caller_evidence() {
    for busy in [true, false] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut session = wire.session(setup, auth);
            let live = wire.live.get().unwrap();
            let expected = if busy {
                assert_eq!(
                    session.transport.submit(binding(), b"prior"),
                    Ok(Submission::Queued)
                );
                Error::Submission(Submission::Busy)
            } else {
                wire.live.set(Some(Current { now: END, ..live }));
                Error::Transport(established::Error::Expired)
            };
            let result = Login::start(
                session,
                auth,
                &build(),
                "test",
                || Some(live),
                |_, _, _| true,
                |_| panic!("unavailable owner"),
            );
            assert_eq!(result.err(), Some(expected));
            assert!(wire.writes.borrow().is_empty());
        });
    }
}

#[test]
fn resamples_after_policy_before_disclosure_and_after_input_before_submission() {
    for case in ["deny", "pin", "route", "identity", "cancel", "expire", "late"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let session = wire.session(setup, auth);
            let current = Cell::new(wire.live.get());
            let result = Login::start(
                session,
                auth,
                &build(),
                "test",
                || current.get(),
                |_, _, _| {
                    let mut live = current.get().unwrap();
                    match case {
                        "deny" => return false,
                        "pin" => live.fingerprint = PeerFingerprint::new([6; 32]),
                        "route" => live.binding.peer.set_port(9988),
                        "identity" => live.context.identity = id(99),
                        "expire" => live.now = END,
                        _ => {}
                    }
                    current.set((case != "cancel").then_some(live));
                    true
                },
                |auth| {
                    assert_eq!(case, "late");
                    current.set(None);
                    input(auth)
                },
            );
            let expected = match case {
                "deny" => Error::Encode(client_init::Error::Unauthorized),
                "expire" => Error::Expired,
                "cancel" | "late" => Error::Cancelled,
                _ => Error::Stale,
            };
            assert_eq!(result.err(), Some(expected));
            assert!(wire.writes.borrow().is_empty());
        });
    }
}

#[test]
fn withdrawn_or_expired_turns_retire_without_sending() {
    for case in ["cancel", "during", "expire", "reverse", "pin"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut login = wire.login(setup, auth);
            let mut live = wire.live.get().unwrap();
            let expected = match case {
                "cancel" => Error::Cancelled,
                "during" => {
                    wire.cancel_on_receive.set(true);
                    Error::Transport(established::Error::Cancelled)
                }
                "expire" => {
                    live.now = END;
                    Error::Expired
                }
                "reverse" => {
                    live.now = Duration::ZERO;
                    Error::ClockReversed
                }
                _ => {
                    live.fingerprint = PeerFingerprint::new([6; 32]);
                    Error::Stale
                }
            };
            wire.live.set((case != "cancel").then_some(live));
            assert_eq!(login.step(id(1)).err(), Some(expected));
            assert_eq!(login.step(id(1)).err(), Some(Error::Closed));
            assert!(wire.writes.borrow().is_empty());
        });
    }
}

#[test]
fn early_malformed_or_resequenced_commands_fail_closed() {
    for case in ["early", "error", "malformed", "sequence"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut login = wire.login(setup, auth);
            if case != "early" {
                assert!(matches!(login.step(id(8)), Ok(Step::Progress)));
            }
            let expected = match case {
                "early" => {
                    wire.command(0, INIT);
                    Error::PrematureWelcome
                }
                "error" => {
                    wire.command(0, b"error id=1 msg=private-fixture");
                    Error::ServerError
                }
                "malformed" => {
                    wire.command(0, b"initserver aclid=private-fixture");
                    Error::Welcome(welcome::Error::Malformed)
                }
                _ => {
                    wire.command(0, INIT);
                    assert!(matches!(login.step(id(8)), Ok(Step::Frame(_))));
                    wire.command(1, ROOM);
                    Error::Sequence
                }
            };
            let error = login.step(id(8)).err().unwrap();
            assert_eq!(error, expected);
            assert!(!format!("{error:?}").contains("private-fixture"));
            assert_eq!(login.step(id(9)).err(), Some(Error::Closed));
        });
    }
}

const INIT: &[u8] = b"initserver aclid=7";
const ROOM: &[u8] =
    b"channellist cid=4 cpid=0 channel_order=0 channel_name=Lobby channel_flag_password=0";
const SELF: &[u8] =
    b"notifycliententerview clid=7 ctid=4 client_nickname=Self client_type=0 client_unique_identifier=self";
const OTHER: &[u8] =
    b"notifycliententerview clid=8 ctid=4 client_nickname=Peer client_type=0 client_unique_identifier=peer";

#[test]
fn encrypted_welcome_reaches_driver_and_preserves_transport_and_membership_origin() {
    for boundary in ["absent", "before", "after"] {
        let wire = Wire::default();
        let mut handoff = None;
        authenticated(|setup, auth, queue| {
            let mut login = wire.login(setup, auth);
            assert!(wire.writes.borrow().is_empty());
            assert!(matches!(login.step(id(10)), Ok(Step::Progress)));
            assert_eq!(wire.writes.borrow().len(), 1);
            assert_client_init(&wire.writes.borrow()[0]);
            let mut damaged = packet(31, 0x22, INIT);
            damaged[0] ^= 1;
            wire.reads.borrow_mut().push_back(damaged);
            assert!(matches!(login.step(id(10)), Ok(Step::Progress)));
            wire.command(0, INIT);
            let Step::Frame(admitted) = login.step(id(10)).unwrap() else {
                panic!("missing admission")
            };
            assert!(matches!(admitted.incoming, Incoming::WelcomeAdmitted(_)));
            assert_eq!((admitted.context, admitted.sequence), (context(), 10));
            queue.push_back(admitted);
            wire.command(0, INIT);
            assert!(matches!(login.step(id(11)), Ok(Step::Progress)));
            wire.command(1, ROOM);
            wire.command(2, SELF);
            wire.command(3, b"channellistfinished");
            assert!(matches!(login.step(id(11)), Ok(Step::Collecting)));
            assert!(matches!(login.step(id(12)), Ok(Step::Collecting)));
            let mut members = None;
            let tree_sequence = if boundary == "before" {
                members = Some(login.complete_member_view(auth.token(), id(13)).unwrap());
                14
            } else {
                13
            };
            let Step::Frame(tree) = login.step(id(tree_sequence)).unwrap() else {
                panic!("missing tree")
            };
            assert!(matches!(tree.incoming, Incoming::Welcome(_)));
            assert_eq!((tree.context, tree.sequence), (context(), tree_sequence));
            queue.push_back(tree);
            if boundary == "after" {
                check(|_, other| {
                    assert_eq!(
                        login.complete_member_view(other.token(), id(99)).err(),
                        Some(Error::Members(members::Error::Stale))
                    );
                });
                wire.command(4, OTHER);
                assert!(matches!(login.step(id(14)), Ok(Step::Collecting)));
                members = Some(login.complete_member_view(auth.token(), id(15)).unwrap());
            }
            let next = login.finish().unwrap();
            let last = if boundary == "after" {
                15
            } else {
                tree_sequence
            };
            assert_eq!(next.last_sequence, last);
            handoff = Some(next);
            members
        });

        let mut next = handoff.unwrap();
        // Login's original outbound flight survives admission. Only its real
        // receipt allows a new batch, at the next position on the same port.
        let transport = &mut next.transport;
        assert_eq!(transport.submit(binding(), b"next"), Ok(Submission::Busy));
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        assert!(matches!(
            transport.step(binding()),
            Ok(established::Step::Receipt {
                batch_complete: true,
                ..
            })
        ));
        assert_eq!(transport.submit(binding(), b"next"), Ok(Submission::Queued));
        assert!(matches!(
            transport.step(binding()),
            Ok(established::Step::Progress)
        ));
        assert_eq!(&wire.writes.borrow().last().unwrap()[8..10], &[0, 32]);
    }
}

#[test]
fn receipt_is_neither_admission_nor_a_member_boundary() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
        assert!(matches!(login.step(id(1)), Ok(Step::IdleUntil(END))));
        assert_eq!(login.finish().err(), Some(Error::TreeIncomplete));
    });
}
