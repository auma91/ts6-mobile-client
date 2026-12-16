mod established_udp;
mod mute_flow;
mod quiet_exit;

use super::*;
use crate::channel::{self, Channel, ChannelPort, Ingress, Registration, Route};
use aes::Aes128;
use eax::{
    aead::{consts::U8, AeadInPlace, KeyInit},
    Eax,
};
use std::{cell::Cell, collections::VecDeque, io, net::SocketAddr, task::Poll};
use ts6_command_frames::{acks::CommandsWithAcks, Position};
use ts6_session::{
    chat::{Chat, Membership, Payloads},
    control::{AudioCapture, Capability, Command, Error as ControlError, Evidence, Target, Update},
    ports::{AudioSource, Clock, KeyPort},
    roster::{MemberId, Roster},
    transport::{
        init1::{ClientPlatform, MobileOs},
        Attempt, AuthenticatedPeer, Backend, Driver, Event, Failure, FailureOrigin, Incoming,
        KeyRequest, VerifiedPeer,
    },
};

const START: Position = Position {
    generation: 7,
    packet_id: 31,
};
const END: Duration = Duration::from_secs(3);

fn frames(client_id: u16) -> CommandsWithAcks {
    CommandsWithAcks::new([42; 64].into(), client_id, START, START, START, START)
}

// SHA-256([0x30, type nibble] || 7u32.to_be_bytes() || [42; 64]).
// Fixed server-side Command and ACK vectors for this synthetic generation.
fn packet(id: u16, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut digest = match kind {
        0x22 | 0x32 => [
            80, 212, 238, 165, 4, 160, 16, 204, 96, 43, 14, 230, 154, 36, 165, 66, 139, 114, 187,
            232, 101, 169, 46, 77, 252, 5, 205, 177, 98, 145, 41, 31,
        ],
        6 => [
            107, 204, 112, 195, 65, 108, 104, 106, 198, 198, 182, 58, 6, 210, 60, 97, 236, 72, 239,
            49, 160, 30, 41, 66, 24, 219, 123, 146, 114, 6, 218, 67,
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

fn client_packet(bytes: &[u8], position: u16, client_id: u16, kind: u8) -> Vec<u8> {
    use sha2::{Digest, Sha256};

    // Same fixture in the client direction (0x31).
    let mut digest = Sha256::new()
        .chain_update([0x31, kind & 0x0f])
        .chain_update(START.generation.to_be_bytes())
        .chain_update([42; 64])
        .finalize();
    let (tag, packet) = bytes.split_at(8);
    let (header, ciphertext) = packet.split_at(5);
    let [hi, lo] = position.to_be_bytes();
    let [client_hi, client_lo] = client_id.to_be_bytes();
    assert_eq!(header, &[hi, lo, client_hi, client_lo, kind]);
    digest[0] ^= header[0];
    digest[1] ^= header[1];
    let cipher = Eax::<Aes128, U8>::new_from_slice(&digest[..16]).unwrap();
    let mut body = ciphertext.to_vec();
    cipher
        .decrypt_in_place_detached((&digest[16..]).into(), header, &mut body, tag.into())
        .unwrap();
    body
}

fn assert_client_init(bytes: &[u8]) {
    let body = client_packet(bytes, START.packet_id, 0, 0x22);
    let command = std::str::from_utf8(&body).unwrap();
    assert!(command.starts_with(r"clientinit client_nickname=Synthetic\stest "));
    assert!(command.contains(" client_platform=Android "));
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
        peer: ([127, 0, 0, 1], 9987).into(),
    }
}

fn build() -> ClientBuild<'static> {
    ClientBuild::loopback_fixture(MobileOs::Android, "Synthetic", &[42; 64], 1).unwrap()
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
    client_id: u16,
    live: Cell<Option<Current>>,
    route: Cell<Option<Route>>,
    withdraw_route: Cell<bool>,
    cancel_on_route: Cell<usize>,
    sequence: Cell<Option<NonZeroU64>>,
    reads: RefCell<VecDeque<Vec<u8>>>,
    writes: RefCell<Vec<Vec<u8>>>,
    cancel_on_receive: Cell<bool>,
    block_write: Cell<Option<usize>>,
}

impl ChannelPort for &Wire {
    fn route(&mut self) -> Option<Route> {
        let remaining = self.cancel_on_route.get();
        if remaining != 0 {
            self.cancel_on_route.set(remaining - 1);
            if remaining == 1 {
                self.live.set(None);
            }
        }
        if self.withdraw_route.get() {
            self.route.take()
        } else {
            self.route.get()
        }
    }

    fn ingress(&mut self) -> Option<Ingress> {
        Some(Ingress {
            route: self.route.get()?,
            sequence: self.sequence.get()?,
            chat_sequence: id(2),
            stamp: None,
        })
    }
}

impl Wire {
    fn session(&self, setup: SetupBinding, auth: &Authentication) -> Session<&Self> {
        self.session_for(setup, auth, binding())
    }

    fn session_for(
        &self,
        setup: SetupBinding,
        auth: &Authentication,
        binding: Binding,
    ) -> Session<&Self> {
        self.live.set(Some(Current {
            binding,
            context: context(),
            token: auth.token(),
            fingerprint: PeerFingerprint::new([5; 32]),
            now: Duration::from_millis(1),
        }));
        Session {
            setup,
            transport: Established::new(frames(self.client_id), binding, END, self).unwrap(),
            binding,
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
                setup.matches(auth.token()) && build.version() == "Synthetic" && hardware == "test"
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

    fn recv_from(&mut self, buf: &mut [u8], _cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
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

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, _cutoff: Duration) -> io::Result<usize> {
        assert_eq!(peer, binding().peer);
        self.writes.borrow_mut().push(bytes.to_vec());
        if self.block_write.get() == Some(self.writes.borrow().len()) {
            return Err(io::ErrorKind::WouldBlock.into());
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

struct Bridge<'a> {
    wire: &'a Wire,
    issued: Cell<Option<Context>>,
    channel: RefCell<Option<Channel<&'a Wire>>>,
}

// Use the real Driver to issue opaque evidence even for identical candidates.
struct Lab<'a, F> {
    peer: SocketAddr,
    setup: &'a Cell<Option<SetupBinding>>,
    frames: &'a RefCell<VecDeque<Frame>>,
    bridge: Option<&'a Bridge<'a>>,
    run: Option<F>,
}

impl<F: FnOnce(SetupBinding, &Authentication)> Backend for Lab<'_, F> {
    type Resolution = Attempt;
    type Connection = ();
    type Request = channel::Request;

    fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
        Ok(attempt)
    }

    fn poll_resolution(
        &mut self,
        op: &mut Attempt,
    ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
        Poll::Ready(Ok((*op, self.peer)))
    }

    fn acquire(&mut self, epoch: NonZeroU64, endpoint: SocketAddr) -> Result<(), Failure> {
        assert_eq!((epoch, endpoint), (context().epoch, self.peer));
        Ok(())
    }

    fn poll_peer(&mut self, _: &mut ()) -> Poll<Result<AuthenticatedPeer, Failure>> {
        Poll::Ready(Ok(AuthenticatedPeer {
            epoch: context().epoch,
            server: context().server,
            endpoint: self.peer,
            fingerprint: PeerFingerprint::new([5; 32]),
        }))
    }

    fn authenticate(&mut self, _: &mut (), auth: &Authentication) -> Result<(), Failure> {
        self.run.take().unwrap()(self.setup.take().unwrap(), auth);
        Ok(())
    }

    fn bind_context(&mut self, _: &mut (), issued: Context) {
        if let Some(bridge) = self.bridge {
            bridge.issued.set(Some(issued));
        }
    }

    fn poll_frame(&mut self, _: &mut ()) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
        self.frames
            .borrow_mut()
            .pop_front()
            .map_or(Poll::Pending, |frame| Poll::Ready(Ok(frame)))
    }

    fn send(&mut self, _: &mut (), command: Command) -> Result<channel::Request, ControlError> {
        let bridge = self.bridge.ok_or(ControlError::Unsupported)?;
        bridge
            .channel
            .borrow_mut()
            .as_mut()
            .unwrap()
            .send(command, bridge.wire.route.get())
    }

    fn quit(&mut self, _: &mut (), _: u64) -> Result<(), Failure> {
        Ok(())
    }

    fn poll_quit(&mut self, _: &mut ()) -> Poll<Result<(), Failure>> {
        Poll::Ready(Ok(()))
    }
}

fn start<F: FnOnce(SetupBinding, &Authentication)>(
    lab: Lab<'_, F>,
) -> (Driver<Lab<'_, F>, Fixed>, Keys) {
    let setup = lab.setup;
    let peer = lab.peer;
    let mut driver = Driver::new(lab, Fixed);
    driver.start(context(), None).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
    driver.approve(context(), peer).unwrap();
    assert!(matches!(driver.poll(), Some((_, Event::Verified))));
    let mut peer = driver.take_verified_peer(context()).unwrap();
    setup.set(peer.take_client_init_binding());
    let keys = Keys(peer);
    driver.authenticate(context(), &keys).unwrap();
    (driver, keys)
}

fn authenticated(
    expect_members: bool,
    run: impl FnOnce(SetupBinding, &Authentication, &mut VecDeque<Frame>) -> Option<members::Completed>,
) {
    let setup = Cell::new(None);
    let queue = RefCell::new(VecDeque::new());
    let members = Cell::new(None);
    let lab = Lab {
        peer: binding().peer,
        setup: &setup,
        frames: &queue,
        bridge: None,
        run: Some(|setup, auth: &Authentication| {
            members.set(run(setup, auth, &mut queue.borrow_mut()));
        }),
    };
    let (mut driver, keys) = start(lab);
    if queue.borrow().is_empty() {
        assert!(driver.poll().is_none());
        return;
    }
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(room))) if room == id(4)));
    let driver = RefCell::new(driver);
    let completed = members.take();
    let ready =
        Driver::ready_with_members(&driver, context(), &keys, Fixed, Fixed, completed).unwrap();
    assert_eq!(ready.members.is_some(), expect_members);
    let snapshot = ready.control.snapshot();
    assert_eq!(
        ready.control.room_name(snapshot.cursor(), id(4)),
        Ok(Some("Lobby"))
    );
    assert!(!ready.control.snapshot().view.microphone_open);
}

fn check(run: impl FnOnce(SetupBinding, &Authentication)) {
    authenticated(false, |setup, auth, _| {
        run(setup, auth);
        None
    });
}

#[test]
fn non_loopback_platform_mismatch_blocks_policy_and_input() {
    let remote = Binding {
        peer: ([192, 0, 2, 1], 9987).into(),
        ..binding()
    };
    for (platform, matches_host) in [
        (ClientPlatform::Windows, cfg!(target_os = "windows")),
        (ClientPlatform::Android, cfg!(target_os = "android")),
        (ClientPlatform::Ios, cfg!(target_os = "ios")),
    ] {
        let wire = Wire::default();
        let policy = Cell::new(false);
        with_verified_peer(remote.peer, |setup, auth| {
            let build = ClientBuild::new(platform, "Synthetic", &[42; 64], 1).unwrap();
            let result = Login::start(
                wire.session_for(setup, auth, remote),
                auth,
                &build,
                "test",
                || wire.live.get(),
                |_, _, _| {
                    policy.set(true);
                    false
                },
                |_| panic!("unapproved build reached input"),
            );
            assert_eq!(
                result.err(),
                Some(Error::Encode(client_init::Error::Unauthorized))
            );
        });
        assert_eq!(policy.get(), matches_host);
        assert!(wire.writes.borrow().is_empty());
    }
}

fn with_verified_peer(peer: SocketAddr, run: impl FnOnce(SetupBinding, &Authentication)) {
    let setup = Cell::new(None);
    let queue = RefCell::new(VecDeque::new());
    start(Lab {
        peer,
        setup: &setup,
        frames: &queue,
        bridge: None,
        run: Some(run),
    });
}

#[test]
fn direct_encoder_checks_the_driver_route_before_requesting_input() {
    let peer = ([192, 0, 2, 1], 9987).into();
    with_verified_peer(peer, |setup, auth| {
        let foreign = if cfg!(target_os = "android") {
            ClientPlatform::Windows
        } else {
            ClientPlatform::Android
        };
        let build = ClientBuild::new(foreign, "Synthetic", &[42; 64], 1).unwrap();
        assert_eq!(
            client_init::encode(
                auth,
                (setup, || panic!("foreign platform sampled the live setup")),
                &build,
                "test",
                |_, _, _| panic!("foreign platform reached policy"),
                |_| panic!("foreign platform reached input"),
                |_| panic!("foreign platform emitted a command"),
            ),
            Err(client_init::Error::Unauthorized)
        );
    });
}

#[test]
fn matching_loopback_port_and_current_cannot_retarget_a_verified_peer() {
    for peer in [([192, 0, 2, 1], 9987).into(), ([127, 0, 0, 1], 9988).into()] {
        with_verified_peer(peer, |setup, auth| {
            let wire = Wire::default();
            let result = Login::start(
                wire.session(setup, auth),
                auth,
                &build(),
                "test",
                || wire.live.get(),
                |_, _, _| panic!("retargeted setup reached policy"),
                |_| panic!("retargeted setup reached input"),
            );
            assert_eq!(result.err(), Some(Error::Stale));
            assert!(wire.writes.borrow().is_empty());
        });
    }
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
    for case in [
        "deny",
        "pin",
        "route",
        "identity",
        "cancel",
        "expire",
        "late",
        "late port",
        "late pin",
    ] {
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
                    let mut live = current.get().unwrap();
                    match case {
                        "late" => current.set(None),
                        "late port" => {
                            live.binding.peer.set_port(9988);
                            wire.live.set(Some(live));
                        }
                        "late pin" => {
                            live.fingerprint = PeerFingerprint::new([6; 32]);
                            current.set(Some(live));
                        }
                        _ => panic!("invalid setup reached input"),
                    }
                    input(auth)
                },
            );
            let expected = match case {
                "deny" => Error::Encode(client_init::Error::Unauthorized),
                "expire" => Error::Expired,
                "cancel" | "late" => Error::Cancelled,
                "late port" => Error::Transport(established::Error::Stale),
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
    for case in ["early", "prefix", "error", "malformed", "sequence"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut login = wire.login(setup, auth);
            if !matches!(case, "early" | "prefix") {
                assert!(matches!(login.step(id(8)), Ok(Step::Progress)));
            }
            let expected = match case {
                "prefix" => {
                    wire.reads
                        .borrow_mut()
                        .push_back(packet(31, 0x32, b"initser"));
                    Error::PrematureWelcome
                }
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
fn admission_changes_only_new_headers_while_both_retry_windows_are_live() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
        wire.block_write.set(Some(2));
        let init = b"initserver clid=9 aclid=4660";
        wire.command(0, init);
        let Step::BlockedUntil(retry) = login.step(id(1)).unwrap() else {
            panic!("admission must wait for the ACK write");
        };
        wire.live.set(Some(Current {
            now: retry,
            ..wire.live.get().unwrap()
        }));
        assert!(matches!(
            login.step(id(1)),
            Ok(Step::Frame(Frame {
                incoming: Incoming::WelcomeAdmitted(_),
                ..
            }))
        ));
        wire.command(0, init);
        assert!(matches!(login.step(id(2)), Ok(Step::Progress)));
        assert!(matches!(login.step(id(2)), Ok(Step::Progress)));
        wire.command(1, ROOM);
        assert!(matches!(login.step(id(2)), Ok(Step::Collecting)));

        let writes = wire.writes.borrow();
        assert_eq!(writes.len(), 6);
        assert_client_init(&writes[0]);
        assert_eq!(client_packet(&writes[1], 31, 0, 6), [0, 31]);
        assert_eq!(writes[2], writes[1]); // blocked ACK
        assert_eq!(writes[3], writes[1]); // duplicate initserver
        assert_eq!(writes[4], writes[0]); // overdue clientinit
        assert_eq!(client_packet(&writes[5], 32, 0x1234, 6), [0, 32]);
    });
}

#[test]
fn preassigned_transport_must_match_and_new_initserver_commands_are_terminal() {
    let conflict = b"initserver aclid=8".as_slice();
    for (client_id, repeat) in [(0, INIT), (0, conflict), (7, INIT), (8, INIT)] {
        check(|setup, auth| {
            let wire = Wire {
                client_id,
                ..Wire::default()
            };
            let mut login = wire.login(setup, auth);
            assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
            wire.command(0, INIT);
            let admission = login.step(id(1));
            assert_eq!(
                client_packet(&wire.writes.borrow()[1], 31, client_id, 6),
                [0, 31]
            );
            if client_id == 8 {
                assert_eq!(
                    admission.err(),
                    Some(Error::Transport(established::Error::Stale))
                );
            } else {
                assert!(matches!(admission, Ok(Step::Frame(_))));
                wire.command(1, repeat);
                assert_eq!(
                    login.step(id(2)).err(),
                    Some(Error::Welcome(welcome::Error::Unexpected))
                );
                assert_eq!(client_packet(&wire.writes.borrow()[2], 32, 7, 6), [0, 32]);
            }
            assert_eq!(login.step(id(3)).err(), Some(Error::Closed));
        });
    }
}

#[test]
fn setup_loss_after_the_initserver_ack_suppresses_admission() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = Login::start(
            wire.session(setup, auth),
            auth,
            &build(),
            "test",
            || {
                let mut current = wire.live.get()?;
                if wire.writes.borrow().len() == 2 {
                    current.fingerprint = PeerFingerprint::new([6; 32]);
                }
                Some(current)
            },
            |_, _, _| true,
            input,
        )
        .unwrap();
        assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
        wire.command(0, INIT);
        assert_eq!(login.step(id(1)).err(), Some(Error::Stale));
        assert_eq!(login.step(id(2)).err(), Some(Error::Closed));
        assert_eq!(wire.writes.borrow().len(), 2);
    });
}

#[test]
fn encrypted_welcome_reaches_driver_and_preserves_transport_and_membership_origin() {
    for boundary in ["absent", "before", "after"] {
        let wire = Wire::default();
        let mut handoff = None;
        authenticated(boundary != "absent", |setup, auth, queue| {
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
        assert_eq!(
            client_packet(wire.writes.borrow().last().unwrap(), 32, 7, 0x22),
            b"next"
        );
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

fn through_tree(
    wire: &Wire,
    login: &mut Login<&Wire, impl FnMut() -> Option<Current>>,
    queue: &mut VecDeque<Frame>,
) {
    assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
    let commands = [INIT, ROOM, SELF, OTHER, b"channellistfinished"];
    for (index, bytes) in commands.into_iter().enumerate() {
        wire.command(index as u16, bytes);
        match login.step(id(index as u64 + 1)).unwrap() {
            Step::Frame(frame) => queue.push_back(frame),
            Step::Collecting => {}
            _ => panic!("missing welcome command"),
        }
    }
    assert_eq!(queue.len(), 2);
}

#[test]
fn settled_login_shows_observations_without_certifying_a_roster() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        through_tree(&wire, &mut login, &mut VecDeque::new());
        let local = MemberId(id(7));
        assert!(login
            .observed_occupants(local, |_| panic!("unsettled"))
            .unwrap()
            .is_none());
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
        let sample = login
            .observed_occupants(local, |uid| match uid {
                "self" => Some(local),
                "peer" => Some(MemberId(id(8))),
                _ => None,
            })
            .unwrap()
            .unwrap();
        assert_eq!(sample.channel, id(4));
        assert_eq!(sample.sequence, id(5));
        assert_eq!(sample.occupants.len(), 2);
        assert_eq!(sample.occupants.iter().filter(|x| x.is_local).count(), 1);
        login.invalidate_member_view(auth.token());
        assert!(login
            .observed_occupants(local, |_| panic!("revoked"))
            .unwrap()
            .is_none());
        assert_eq!(login.finish().unwrap().last_sequence(), 5);
    });
}

#[test]
fn final_receipt_does_not_consume_a_queued_departure() {
    let wire = Wire::default();
    let mut handoff = None;
    authenticated(false, |setup, auth, queue| {
        let mut login = wire.login(setup, auth);
        through_tree(&wire, &mut login, queue);
        let completed = login.complete_member_view(auth.token(), id(6)).unwrap();
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        wire.command(5, b"notifyclientleftview clid=8");
        assert!(matches!(login.step(id(7)), Ok(Step::Progress)));
        assert!(login.settled().unwrap());
        assert_eq!(wire.reads.borrow().len(), 1);
        assert!(matches!(login.step(id(7)), Ok(Step::Collecting)));
        assert!(login.settled().unwrap());
        assert!(login
            .observed_occupants(MemberId(id(7)), |_| panic!("retired"))
            .unwrap()
            .is_none());
        handoff = Some(login.finish().unwrap());
        Some(completed)
    });
    assert_eq!(handoff.unwrap().last_sequence(), 7);
}

#[test]
fn command_gap_revokes_membership_on_both_sides_of_completion() {
    for completed_first in [true, false] {
        let wire = Wire::default();
        let mut handoff = None;
        authenticated(false, |setup, auth, queue| {
            let mut login = wire.login(setup, auth);
            through_tree(&wire, &mut login, queue);
            let completed =
                completed_first.then(|| login.complete_member_view(auth.token(), id(6)).unwrap());
            // Withhold packet 36. The missing command may retire a speaker.
            wire.command(6, NEW_ENTRY);
            assert!(matches!(login.step(id(7)), Ok(Step::Progress)));
            wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
            assert!(matches!(login.step(id(7)), Ok(Step::Progress)));
            if !completed_first {
                assert_eq!(
                    login.complete_member_view(auth.token(), id(7)).err(),
                    Some(Error::Members(members::Error::Incomplete))
                );
            }
            handoff = Some(login.finish().unwrap());
            completed
        });
        assert!(handoff.is_some());
    }
}

#[test]
fn command_gap_suppresses_observations_without_consuming_the_missing_command() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        through_tree(&wire, &mut login, &mut VecDeque::new());
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
        let local = MemberId(id(7));
        let lookup = |uid: &str| match uid {
            "self" => Some(local),
            "peer" => Some(MemberId(id(8))),
            _ => None,
        };
        let writes = wire.writes.borrow().len();

        // ACK positions are independent of the regular command stream.
        wire.reads.borrow_mut().push_back(packet(33, 6, &[0, 31]));
        assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
        let before = login.observed_occupants(local, lookup).unwrap().unwrap();
        assert_eq!(before.occupants.len(), 2);

        // Packet 36 contains a departure. Packet 37 arrives first.
        let withheld = packet(36, 0x22, b"notifyclientleftview clid=8");
        wire.command(6, NEW_ENTRY);
        assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
        assert!(login.settled().unwrap());
        assert!(login.observed_occupants(local, lookup).unwrap().is_none());
        assert!(matches!(login.step(id(6)), Ok(Step::IdleUntil(END))));
        assert!(login
            .observed_occupants(local, |_| panic!("gap"))
            .unwrap()
            .is_none());
        assert_eq!(wire.writes.borrow().len(), writes);

        wire.reads.borrow_mut().push_back(withheld);
        assert!(matches!(login.step(id(6)), Ok(Step::Collecting)));
        wire.command(6, NEW_ENTRY);
        assert!(matches!(login.step(id(7)), Ok(Step::Collecting)));
        assert_eq!(wire.writes.borrow().len(), writes + 2);
        assert_eq!(login.finish().unwrap().last_sequence(), 7);
    });
}

#[test]
fn public_handoff_preserves_welcome_receipts_and_encrypted_channel_positions() {
    handoff("send", None, None);
}

const NEW_ENTRY: &[u8] =
    b"notifycliententerview clid=9 ctid=4 client_nickname=New client_type=0 client_unique_identifier=new";

#[test]
fn remote_change_after_member_completion_preserves_login_receipt_and_chat() {
    for change in [
        NEW_ENTRY,
        br"notifycliententerview clid=9 ctid=4 client_nickname=New\sUser client_type=0 client_unique_identifier=new\/= client_meta_data|clid=10 ctid=0 client_nickname=Query client_type=1",
        b"notifyclientleftview clid=8 reasonid=8",
        b"notifyclientmoved clid=8 ctid=9",
    ] {
        handoff("send", None, Some(change));
    }
}

#[test]
fn remote_entry_cannot_override_withdrawal_or_reuse_its_sequence() {
    handoff(
        "withdraw",
        Some(established::Error::Cancelled),
        Some(NEW_ENTRY),
    );
    handoff("sequence", None, Some(NEW_ENTRY));
}

#[test]
fn handoff_rejects_stale_evidence_and_unsettled_login_without_io() {
    use established::Error::{Cancelled, ClockReversed, Expired, Stale, Unsettled};
    for (case, error) in [
        ("setup", Stale),
        ("route setup", Stale),
        ("session", Stale),
        ("peer", Stale),
        ("candidate", Stale),
        ("route", Cancelled),
        ("withdraw", Cancelled),
        ("cancel at handoff", Cancelled),
        ("clock", ClockReversed),
        ("deadline", Expired),
        ("outstanding", Unsettled),
    ] {
        handoff(case, Some(error), None);
    }
}

#[test]
fn post_tree_member_boundary_remains_the_channel_sequence_floor() {
    handoff("sequence", None, None);
}

struct PendingChannel<'a> {
    registration: Registration,
    continuation: Continuation<&'a Wire>,
    members: members::Completed,
    route_token: SetupToken,
}

fn prepare_channel<'a>(
    case: &str,
    change: Option<&[u8]>,
    wire: &'a Wire,
    setup: SetupBinding,
    auth: &Authentication,
    queue: &mut VecDeque<Frame>,
) -> PendingChannel<'a> {
    let mut registered = binding();
    if case == "session" {
        registered.session += 1;
    }
    let mut registration = Registration::new(auth, registered).unwrap();
    let mut route_token = auth.token();
    if matches!(case, "setup" | "route setup") {
        // Same candidate and binding. In the first case even the route and
        // registration agree with each other, but belong to another login.
        check(|_, other| {
            route_token = other.token();
            if case == "setup" {
                registration = Registration::new(other, registered).unwrap();
            }
        });
    }
    assert_eq!(registration.reserve_code().unwrap().get(), 1);
    let mut login = wire.login(setup, auth);
    through_tree(wire, &mut login, queue);
    assert!(!login.settled().unwrap());
    let members = login.complete_member_view(auth.token(), id(6)).unwrap();
    let mut last = 6;
    if case != "outstanding" {
        // A guessed ACK for the next send consumes its position even on a miss.
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 32]));
        assert!(matches!(login.step(id(7)), Ok(Step::Progress)));
        assert!(!login.settled().unwrap());

        if let Some(command) = change {
            wire.command(5, command);
        }
        wire.reads.borrow_mut().push_back(packet(32, 6, &[0, 31]));
        if change.is_some() {
            assert!(matches!(login.step(id(7)).unwrap(), Step::Collecting));
            assert!(!login.settled().unwrap());
            last = 7;
        }
        assert!(matches!(login.step(id(last + 1)), Ok(Step::Progress)));
        assert!(login.settled().unwrap());
    }
    let continuation = login.finish().unwrap();
    assert_eq!(continuation.last_sequence(), last);
    PendingChannel {
        registration,
        continuation,
        members,
        route_token,
    }
}

fn handoff(case: &str, rejection: Option<established::Error>, change: Option<&[u8]>) {
    let wire = Wire::default();
    let bridge = Bridge {
        wire: &wire,
        issued: Cell::new(None),
        channel: RefCell::new(None),
    };
    let setup = Cell::new(None);
    let queue = RefCell::new(VecDeque::new());
    let pending = Cell::new(None);
    let (mut driver, keys) = start(Lab {
        peer: binding().peer,
        setup: &setup,
        frames: &queue,
        bridge: Some(&bridge),
        run: Some(|setup, auth: &Authentication| {
            pending.set(Some(prepare_channel(
                case,
                change,
                &wire,
                setup,
                auth,
                &mut queue.borrow_mut(),
            )));
        }),
    });
    assert!(matches!(driver.poll(), Some((_, Event::Admitted))));
    assert!(matches!(driver.poll(), Some((_, Event::Ready(room))) if room == id(4)));
    let driver = RefCell::new(driver);
    let PendingChannel {
        registration,
        continuation,
        members,
        route_token,
    } = pending.take().unwrap();
    let ready =
        Driver::ready_with_members(&driver, context(), &keys, Fixed, Fixed, Some(members)).unwrap();
    let mut control = ready.control;
    let changed = change.is_some();
    assert_eq!(ready.members.is_none(), changed);
    assert_eq!(control.snapshot().view.channel, Some(id(4)));
    let payloads = Payloads::default();
    let mut chat = Chat::new(&control, payloads.clone());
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
    let mut issued = bridge.issued.get().unwrap();
    wire.route
        .set(Route::capture(route_token, &mut chat, &control));
    let mut live = wire.live.get().unwrap();
    match case {
        "peer" => live.binding.peer.set_port(9988),
        "clock" => live.now = Duration::ZERO,
        "deadline" => live.now = END,
        "candidate" => issued = context(),
        "route" => wire.route.set(None),
        "withdraw" => wire.withdraw_route.set(true),
        // Registration accepts the first route. The final sample still
        // returns the old route but cancels the connection before returning.
        "cancel at handoff" => wire.cancel_on_route.set(2),
        _ => {}
    }
    wire.live.set(Some(live));
    // A transfer must not drain queued ingress or retry a setup write.
    // Each intervening remote command consumes one sequence and one ACK.
    let (sequence, setup_writes, offset) = if changed { (8, 7, 6) } else { (7, 6, 5) };
    wire.sequence.set(Some(id(sequence)));
    wire.command(0, INIT);
    let result = registration.continue_login(issued, payloads, continuation);
    assert_eq!(wire.reads.borrow().len(), 1);
    assert_eq!(wire.writes.borrow().len(), setup_writes);
    if let Some(error) = rejection {
        assert_eq!(result.err(), Some(error), "{case}");
        return;
    }
    let mut channel = result.unwrap();
    if let Some(members) = ready.members {
        let stamp = members
            .publish(
                &driver,
                &control,
                &mut Roster::new(&control),
                MemberId(id(7)),
                |uid| match uid {
                    "self" => Some(MemberId(id(7))),
                    "peer" => Some(MemberId(id(8))),
                    _ => None,
                },
            )
            .unwrap();
        assert_eq!(stamp.sequence, id(6));
    }
    // Exact welcome retries get their original ACK without another command.
    assert!(matches!(channel.step(), Ok(channel::Step::Progress)));
    assert_eq!(wire.writes.borrow()[setup_writes], wire.writes.borrow()[1]);
    assert!(matches!(channel.step(), Ok(channel::Step::IdleUntil(END))));
    if case == "sequence" {
        wire.sequence.set(Some(id(sequence - 1)));
        wire.command(offset, b"error id=0 msg=ok return_code=2");
        assert_eq!(channel.step().err(), Some(established::Error::Stale));
        assert_eq!(channel.step().err(), Some(established::Error::Closed));
        return;
    }

    bridge.channel.replace(Some(channel));
    let draft = chat
        .draft(&control, scope, Target::Channel(id(4)), "next")
        .unwrap();
    chat.send(&mut control, draft, id(11)).unwrap();
    let mut channel = bridge.channel.take().unwrap();
    assert!(matches!(channel.step(), Ok(channel::Step::Progress)));
    assert_eq!(
        client_packet(&wire.writes.borrow()[setup_writes + 1], 32, 7, 0x22),
        b"sendtextmessage targetmode=2 msg=next return_code=2"
    );
    for (position, wake) in [(31, Duration::from_millis(251)), (33, END)] {
        wire.reads
            .borrow_mut()
            .push_back(packet(position, 6, &[0, 32]));
        assert!(matches!(channel.step(), Ok(channel::Step::Progress)));
        assert!(matches!(channel.step(), Ok(channel::Step::IdleUntil(t)) if t == wake));
    }
    wire.command(offset, b"error id=0 msg=ok return_code=2");
    let channel::Step::Outcome(frame) = channel.step().unwrap() else {
        panic!("missing authenticated channel outcome")
    };
    assert_eq!(
        &wire.writes.borrow()[setup_writes + 2][8..13],
        &[0, 31 + offset as u8, 0, 7, 6]
    );
    assert_eq!((frame.context, frame.sequence), (issued, sequence));
    queue.borrow_mut().push_back(frame);
    assert!(matches!(driver.borrow_mut().poll(),
        Some((ctx, Event::Update(seq, Update::Ack(request, true)))) if ctx == issued && seq == sequence && request == id(11)));
}

#[test]
fn unfinished_prefix_after_tree_blocks_even_an_acknowledged_login() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        through_tree(&wire, &mut login, &mut VecDeque::new());
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
        assert!(login.settled().unwrap());
        wire.reads
            .borrow_mut()
            .push_back(packet(36, 0x32, b"notifyclient"));
        assert!(matches!(login.step(id(6)), Ok(Step::Progress)));
        assert!(!login.settled().unwrap());
        assert_eq!(login.finish().err(), Some(Error::InputPending));
    });
}

#[test]
fn blocked_departure_cannot_be_overtaken_by_a_member_boundary_or_transfer() {
    for action in ["finish", "drain", "retag"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut login = wire.login(setup, auth);
            through_tree(&wire, &mut login, &mut VecDeque::new());
            wire.block_write.set(Some(wire.writes.borrow().len() + 1));
            wire.command(5, b"notifyclientleftview clid=8 reasonid=8");
            assert!(matches!(login.step(id(6)), Ok(Step::BlockedUntil(_))));
            assert!(login.input_pending());
            assert_eq!(
                login.complete_member_view(auth.token(), id(7)).err(),
                Some(Error::Members(members::Error::Incomplete))
            );
            if action == "finish" {
                assert_eq!(login.finish().err(), Some(Error::InputPending));
            } else if action == "retag" {
                assert_eq!(login.step(id(8)).err(), Some(Error::Sequence));
            } else {
                let mut live = wire.live.get().unwrap();
                live.now += Duration::from_millis(250);
                wire.live.set(Some(live));
                assert!(matches!(login.step(id(6)), Ok(Step::Collecting)));
                assert!(!login.input_pending());
                assert_eq!(login.finish().unwrap().last_sequence, 6);
            }
        });
    }
}

#[test]
fn unrelated_text_is_routed_with_original_context_and_tree_survives() {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        through_tree(&wire, &mut login, &mut VecDeque::new());
        let text = b"notifytextmessage targetmode=2 invokerid=8 msg=hi";
        wire.command(5, text);
        let Step::Text {
            token,
            context: source,
            sequence,
            command,
        } = login.step(id(6)).unwrap()
        else {
            panic!("missing text handoff")
        };
        assert!(token == auth.token());
        assert_eq!(source, context());
        assert_eq!(sequence, id(6));
        assert_eq!(command.as_bytes(), text);
        assert!(login.complete_member_view(token, id(7)).is_ok());
        assert_eq!(login.finish().unwrap().last_sequence, 7);
    });
}

#[test]
fn post_tree_remote_changes_revoke_only_membership() {
    for change in [
        &b"notifyclientleftview clid=8 reasonid=8"[..],
        b"notifyclientmoved ctid=9 clid=8",
        b"notifyclientleftview clid=8|clid=9",
    ] {
        let wire = Wire::default();
        let mut handoff = None;
        authenticated(false, |setup, auth, queue| {
            let mut login = wire.login(setup, auth);
            through_tree(&wire, &mut login, queue);
            wire.command(5, change);
            assert!(matches!(login.step(id(6)), Ok(Step::Collecting)));
            assert_eq!(
                login.complete_member_view(auth.token(), id(7)).err(),
                Some(Error::Members(members::Error::Incomplete))
            );
            handoff = Some(login.finish().unwrap());
            None
        });
        assert_eq!(handoff.unwrap().last_sequence, 7);
    }
}

#[test]
fn explicit_revocation_while_login_owns_the_decoder_is_setup_scoped() {
    for revoke in [false, true] {
        let wire = Wire::default();
        let mut handoff = None;
        authenticated(!revoke, |setup, auth, queue| {
            let mut login = wire.login(setup, auth);
            through_tree(&wire, &mut login, queue);
            let completed = login.complete_member_view(auth.token(), id(6)).unwrap();
            check(|_, other| login.invalidate_member_view(other.token()));
            if revoke {
                login.invalidate_member_view(auth.token());
            }
            handoff = Some(login.finish().unwrap());
            Some(completed)
        });
        assert!(handoff.is_some());
    }
}

#[test]
fn unsafe_entries_after_member_completion_retire_login_before_the_receipt() {
    let user = "clid=9 ctid=4 client_nickname=New client_type=0 client_unique_identifier=new";
    let query = "clid=10 ctid=0 client_nickname=Query client_type=1";
    for rows in [
        user.replace("clid=9", "clid=7"),
        format!("{user}|{}", query.replace("clid=10", "clid=07")),
        format!("{user}|{}", query.replace("clid=10", "clid=09")),
        format!("{user}|{}", user.replace("clid=9", "clid=10")),
        format!("{user}|"),
        format!("{user}|clid=10 ctid=4"),
        format!("{user} clid=7"),
        format!("{user} reasonid=x"),
        format!(r"{user} ignored=\x"),
        format!("{user}\n"),
        user.replace("clid=9", "clid=0"),
        user.replace("clid=9", "clid=65536"),
        user.replace("clid=9 ", ""),
        user.replace("ctid=4", "ctid=0"),
        user.replace("ctid=4", "ctid=x"),
        user.replace("client_type=0", "client_type=2"),
        user.replace("New", r"\s"),
        user.replace("New", r"bad\nname"),
        user.replace("New", &"a".repeat(257)),
        user.replace(" client_unique_identifier=new", ""),
        user.replace("=new", "="),
        user.replace("=new", r"=bad\suid"),
        user.replace("=new", r"=bad\tuid"),
        query.replace("ctid=0 ", ""),
        query.replace("client_nickname=Query ", ""),
    ] {
        let command = format!("notifycliententerview {rows}");
        assert_change_retires_login(command.as_bytes(), true);
    }
}

#[test]
fn post_tree_local_ambiguous_or_malformed_events_retire_login() {
    for change in [
        &b"notifyclientleftview clid=7"[..],
        b"notifycliententerview clid=7 ctid=9 client_nickname=Self client_type=0 client_unique_identifier=self",
        b"notifycliententerview clid=8 ctid=4|clid=07 ctid=9",
        b"notifycliententerview clid=8 clid=7 ctid=9",
        b"notifycliententerview clid=7 ctid=4",
        b"notifycliententerview ctid=9",
        b"notifyclientmoved clid=7 ctid=9",
        b"notifyclientleftview clid=8|clid=7",
        b"notifyclientmoved clid=8 ctid=4|clid=7 ctid=9",
        b"notifyclientleftview clid=8 clid=7",
        b"notifyclientleftview clid=8|",
        b"notifyclientleftview clid=8|clid=8",
        b"notifyclientleftview clid=0",
        b"notifyclientleftview clid=65536",
        b"notifyclientleftview reasonid=8",
        b"notifyclientleftview clid=8 reasonmsg=bad\\x",
        b"notifyclientleftview clid=8\n",
        b"notifyclientmoved clid=8",
        b"notifyclientmoved clid=8 ctid=0",
        b"notifyclientmoved clid=8 ctid=x",
        b"notifyclientleftviewextra clid=8",
        b"error id=1",
        QUIT,
    ] {
        for completed in [false, true] {
            assert_change_retires_login(change, completed);
        }
    }
}

fn assert_change_retires_login(change: &[u8], completed: bool) {
    check(|setup, auth| {
        let wire = Wire::default();
        let mut login = wire.login(setup, auth);
        through_tree(&wire, &mut login, &mut VecDeque::new());
        let _members = completed.then(|| login.complete_member_view(auth.token(), id(6)).unwrap());
        wire.command(5, change);
        wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
        assert!(matches!(
            login.step(id(if completed { 7 } else { 6 })),
            Err(Error::Welcome(_) | Error::ServerError)
        ));
        assert_eq!(login.finish().err(), Some(Error::Closed));
        assert_eq!(wire.reads.borrow().len(), 1);
    });
}

const QUIT: &[u8] = b"initserver aclid=7 virtualserver_hostmessage_mode=3";

#[test]
fn host_quit_uses_next_command_once_even_with_pending_ack_or_blocked_write() {
    for case in ["pending", "acked", "blocked", "fragmented"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let metadata = "x".repeat(500);
            let mut login = Login::start(
                wire.session(setup, auth),
                auth,
                &build(),
                "test",
                || wire.live.get(),
                |_, _, _| true,
                |auth| {
                    let mut fields = input(auth)?;
                    if case == "fragmented" {
                        fields.metadata = &metadata;
                    }
                    Ok(fields)
                },
            )
            .unwrap();
            let count = if case == "fragmented" { 2 } else { 1 };
            for _ in 0..count {
                assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
            }
            if case == "acked" {
                wire.reads.borrow_mut().push_back(packet(31, 6, &[0, 31]));
                assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
            }
            if case == "blocked" {
                wire.block_write.set(Some(3));
            }
            wire.command(0, QUIT);
            assert_eq!(
                login.step(id(1)).err(),
                Some(Error::Welcome(welcome::Error::HostRequestedQuit))
            );
            assert_eq!(login.step(id(2)).err(), Some(Error::Closed));
            let writes = wire.writes.borrow();
            assert_eq!(writes.len(), count + 2);
            assert_eq!(client_packet(&writes[count], 31, 0, 6), [0, 31]);
            let quit = client_packet(&writes[count + 1], START.packet_id + count as u16, 0, 0x22);
            assert_eq!(quit, b"clientdisconnect reasonid=8 reasonmsg=Shutdown");
        });
    }
}

#[test]
fn host_quit_rechecks_caller_and_port_after_the_response_ack() {
    for case in ["cancel", "expired", "stale", "port"] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut login = Login::start(
                wire.session(setup, auth),
                auth,
                &build(),
                "test",
                || {
                    let mut live = wire.live.get()?;
                    if wire.writes.borrow().len() == 2 {
                        match case {
                            "cancel" => return None,
                            "expired" => live.now = END,
                            "stale" => live.binding.session += 1,
                            _ => wire.live.set(None),
                        }
                    }
                    Some(live)
                },
                |_, _, _| true,
                input,
            )
            .unwrap();
            assert!(matches!(login.step(id(1)), Ok(Step::Progress)));
            wire.command(0, QUIT);
            assert_eq!(
                login.step(id(1)).err(),
                Some(Error::Welcome(welcome::Error::HostRequestedQuit))
            );
            assert_eq!(wire.writes.borrow().len(), 2);
        });
    }
}

#[test]
fn disconnect_cannot_overtake_partial_writes_or_extend_the_setup_deadline() {
    for partial in [true, false] {
        check(|setup, auth| {
            let wire = Wire::default();
            let mut transport = wire.session(setup, auth).transport;
            let command = if partial { &[0; 500][..] } else { b"test" };
            assert_eq!(transport.submit(binding(), command), Ok(Submission::Queued));
            assert!(matches!(
                transport.step_request(binding()),
                Ok(established::Step::Progress)
            ));
            let (deadline, expected) = if partial {
                (END, established::Error::PrematureResponse)
            } else {
                (Duration::from_millis(1), established::Error::Expired)
            };
            assert_eq!(
                transport.disconnect_once(binding(), deadline),
                Err(expected)
            );
            assert_eq!(wire.writes.borrow().len(), 1);
        });
    }
}
