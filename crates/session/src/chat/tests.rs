use super::*;
use crate::control::{AudioCapture, DenialReason, Evidence, Permissions, Update, ACK_TIMEOUT_MS};
use crate::ports::mock::{MockAudio, MockKey, MockTransport};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const LOCAL: Id = Id::new(10).unwrap();
const PEER: Id = Id::new(11).unwrap();
const OTHER: Id = Id::new(12).unwrap();
const ROOM: Id = Id::new(21).unwrap();
const SIDE: Id = Id::new(22).unwrap();
const ALLOWED: Capability = Capability::Available(Evidence::Synthetic);
const DENIED: Capability = Capability::Denied(DenialReason::PermissionMissing, Evidence::Synthetic);
const WRONG: Error = Error::Control(control::Error::WrongTarget);
const STALE: Error = Error::Control(control::Error::Stale);
const DUPLICATE: Error = Error::Control(control::Error::Duplicate);
const UNKNOWN: Error = Error::Control(control::Error::Unverified);
const BUSY: Error = Error::Control(control::Error::Busy);
const PEERS: &[Peer] = &[
    Peer {
        uid: PEER,
        channel: Some(ROOM),
        send_private: ALLOWED,
    },
    Peer {
        uid: OTHER,
        channel: Some(SIDE),
        send_private: DENIED,
    },
];

fn id(n: u64) -> Id {
    Id::new(n).unwrap()
}

#[derive(Clone, Default)]
struct Time(Rc<Cell<u64>>);

impl Clock for Time {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

struct Adapter {
    payloads: Payloads,
    seen: Rc<RefCell<Vec<Payload>>>,
    fail: Rc<Cell<Option<control::Error>>>,
    transport: MockTransport,
}

impl Transport for Adapter {
    fn enqueue(&mut self, command: Command) -> Result<(), control::Error> {
        if let Intent::Send { target, draft } = command.intent {
            let wrong_target = if target == Target::Server {
                Target::Peer(PEER)
            } else {
                Target::Server
            };
            for wrong in [
                Command {
                    intent: Intent::Send {
                        target: wrong_target,
                        draft,
                    },
                    ..command
                },
                Command {
                    intent: Intent::Send {
                        target,
                        draft: id(draft.get() + 1),
                    },
                    ..command
                },
                Command {
                    id: id(command.id.get() + 1),
                    ..command
                },
                Command {
                    context: Context::new(
                        command.context.server,
                        command.context.identity,
                        command.context.epoch,
                    ),
                    ..command
                },
            ] {
                assert!(self.payloads.take(wrong).is_none());
            }
            let payload = self
                .payloads
                .take(command)
                .ok_or(control::Error::WrongTarget)?;
            assert!(self.payloads.take(command).is_none());
            self.seen.borrow_mut().push(payload);
            if let Some(error) = self.fail.get() {
                return Err(error);
            }
        }
        self.transport.enqueue(command)
    }

    fn complete(&mut self, context: Context, id: RequestId) {
        self.transport.complete(context, id);
    }

    fn cancel(&mut self, context: Context, id: RequestId) {
        self.transport.cancel(context, id);
    }

    fn disconnect(&mut self, context: Context) {
        self.transport.disconnect(context);
    }
}

#[derive(Default)]
struct AudioProbe {
    device: MockAudio,
    starts: u32,
}

impl AudioSource for Rc<RefCell<AudioProbe>> {
    fn start(&mut self, capture: AudioCapture) -> Result<(), control::Error> {
        let mut audio = self.borrow_mut();
        audio.starts += 1;
        audio.device.start(capture)
    }

    fn stop_and_purge(&mut self) {
        self.borrow_mut().device.stop_and_purge();
    }
}

struct Fixture {
    chat: Chat,
    control: Control<Adapter, Rc<RefCell<AudioProbe>>, Time>,
    audio: Rc<RefCell<AudioProbe>>,
    keys: MockKey,
    clock: Time,
    seen: Rc<RefCell<Vec<Payload>>>,
    fail: Rc<Cell<Option<control::Error>>>,
    scope: Scope,
    control_sequence: u64,
}

impl Fixture {
    fn new() -> Self {
        Self::with_identity(id(2))
    }

    fn with_identity(identity: Id) -> Self {
        let keys = MockKey {
            server: id(1),
            identity,
            locked: false,
        };
        let payloads = Payloads::default();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let fail = Rc::new(Cell::new(None));
        let clock = Time::default();
        let audio = Rc::new(RefCell::new(AudioProbe::default()));
        let control = Control::ready(
            Context::new(keys.server, keys.identity, id(1)),
            ROOM,
            &keys,
            Adapter {
                payloads: payloads.clone(),
                seen: seen.clone(),
                fail: fail.clone(),
                transport: MockTransport::default(),
            },
            audio.clone(),
            clock.clone(),
        )
        .unwrap();
        let mut chat = Chat::new(&control, payloads);
        let scope = chat.sync(&control).unwrap();
        Self {
            chat,
            control,
            audio,
            keys,
            clock,
            seen,
            fail,
            scope,
            control_sequence: 0,
        }
    }

    fn access(&mut self, sequence: u64, server: Capability, channel: Capability, peers: &[Peer]) {
        self.scope = self.chat.sync(&self.control).unwrap();
        self.chat
            .replace_membership(
                &self.control,
                self.scope,
                id(sequence),
                Membership {
                    local: LOCAL,
                    peers,
                    send_server: server,
                    send_channel: channel,
                },
            )
            .unwrap();
    }

    fn allow(&mut self, sequence: u64) {
        self.access(sequence, ALLOWED, ALLOWED, PEERS);
    }

    fn draft(&mut self, target: Target, text: &str) -> Id {
        self.chat
            .draft(&self.control, self.scope, target, text)
            .unwrap()
    }

    fn send(&mut self, handle: Id, request: u64) -> Result<ReceiptId, Error> {
        self.chat.send(&mut self.control, handle, id(request))
    }

    fn submit(&mut self, request: u64, intent: Intent) -> Result<(), control::Error> {
        self.control.submit(Command {
            schema: control::SCHEMA,
            context: self.control.snapshot().context,
            id: id(request),
            intent,
        })
    }

    fn destination(&self, target: Target) -> Result<TextDestination, Error> {
        self.chat
            .text_destination(&self.control, self.scope, target)
    }

    fn event(&mut self, update: Update) -> Result<(), control::Error> {
        self.control_sequence += 1;
        self.control.update(
            self.control.snapshot().context,
            self.control_sequence,
            update,
        )
    }

    fn receive(
        &mut self,
        sequence: u64,
        sender: Id,
        recipient: Target,
        text: &str,
        echo: Option<ReceiptId>,
    ) -> Result<(), Error> {
        self.chat.receive(
            &self.control,
            self.scope,
            id(sequence),
            Incoming {
                sender,
                recipient,
                text,
                echo,
            },
        )
    }

    fn last(&self) -> &Attempt {
        self.chat.attempts.back().unwrap()
    }
}

#[test]
fn text_destination_keeps_server_and_private_permissions_independent() {
    let mut f = Fixture::new();
    let room = Target::Channel(ROOM);
    let side = Target::Channel(SIDE);
    let peer = Target::Peer(OTHER);
    assert_eq!(f.destination(room).unwrap().access, TextAccess::Unknown);
    assert_eq!(f.destination(peer).unwrap().access, TextAccess::Unknown);
    let peers = [Peer {
        send_private: ALLOWED,
        ..PEERS[1]
    }];
    f.access(1, ALLOWED, DENIED, &peers);
    for (target, access) in [
        (room, TextAccess::Denied),
        (side, TextAccess::MembershipRequired),
        (Target::Server, TextAccess::Allowed),
        (peer, TextAccess::Allowed),
    ] {
        assert_eq!(
            f.destination(target),
            Ok(TextDestination {
                target,
                actual_channel: ROOM,
                access,
            })
        );
    }
    assert_eq!(f.destination(Target::Peer(PEER)), Err(WRONG));
    assert_eq!(f.destination(Target::Peer(LOCAL)), Err(WRONG));
    assert_eq!(
        f.chat
            .draft(&f.control, f.scope, Target::Peer(LOCAL), "self"),
        Err(WRONG)
    );

    let check = f.chat.begin_peer_check(OTHER);
    assert_eq!(f.destination(peer).unwrap().access, TextAccess::Unknown);
    assert!(!f.chat.can_send_peer(&check, OTHER));
    f.access(2, DENIED, ALLOWED, &peers);
    assert_eq!(f.destination(peer).unwrap().access, TextAccess::Allowed);
    assert!(f.chat.can_send_peer(&check, OTHER));
    assert_eq!(
        f.destination(Target::Server).unwrap().access,
        TextAccess::Denied
    );
}

#[test]
fn text_destination_permits_text_with_denied_microphone() {
    let mut f = Fixture::new();
    f.event(Update::MicPermission(false)).unwrap();
    let before = f.control.snapshot();
    assert_eq!(
        f.submit(1, Intent::Press(before.view.capture_generation)),
        Err(control::Error::MicDenied)
    );
    f.allow(1);
    let target = Target::Channel(ROOM);
    assert_eq!(f.destination(target).unwrap().access, TextAccess::Allowed);
    let draft = f.draft(target, "synthetic text with mic denied");
    let receipt = f.send(draft, 1).unwrap();
    f.event(Update::Ack(receipt.request, true)).unwrap();
    f.chat.sync(&f.control).unwrap();
    assert_eq!(f.last().outcome(), Outcome::Accepted);
    assert_eq!(f.seen.borrow()[0].text(), "synthetic text with mic denied");
    let after = f.control.snapshot().view;
    assert_eq!(after.channel, before.view.channel);
    assert_eq!(after.capture_generation, before.view.capture_generation);
    assert!(!after.mic_allowed && !after.microphone_open);
    assert_eq!(f.audio.borrow().starts, 0);
}

#[test]
fn text_destination_browsing_preserves_active_capture_and_mute() {
    let mut f = Fixture::new();
    f.event(Update::MicPermission(true)).unwrap();
    f.event(Update::Permissions(
        ROOM,
        Permissions {
            talk: ALLOWED,
            ..Permissions::default()
        },
    ))
    .unwrap();
    let generation = f.control.snapshot().view.capture_generation;
    f.submit(1, Intent::Press(generation)).unwrap();
    f.allow(1);
    let capture = f.audio.borrow().device.registration().unwrap();
    assert!(f.audio.borrow_mut().device.capture(capture, 42));
    for microphone_open in [true, false] {
        if !microphone_open {
            f.submit(2, Intent::Mute).unwrap();
            assert_eq!(f.chat.sync(&f.control), Ok(f.scope));
        }
        let before = f.control.snapshot();
        assert_eq!(before.view.microphone_open, microphone_open);
        assert_eq!(
            f.destination(Target::Channel(SIDE)).unwrap().access,
            TextAccess::MembershipRequired
        );
        assert_eq!(f.destination(Target::Server).unwrap().actual_channel, ROOM);
        assert_eq!(f.control.snapshot(), before);
        assert_eq!(
            f.audio.borrow().device.registration(),
            microphone_open.then_some(capture)
        );
        assert_eq!(f.audio.borrow().starts, 1);
        if microphone_open {
            assert!(f.control.can_transmit_audio(capture));
            assert_eq!(f.audio.borrow_mut().device.take(capture), Some(42));
        }
    }
}

#[test]
fn text_destination_denial_and_movement_preserve_the_exact_draft() {
    let mut f = Fixture::new();
    let room = Target::Channel(ROOM);
    let side = Target::Channel(SIDE);
    f.allow(1);
    assert_eq!(f.destination(room).unwrap().access, TextAccess::Allowed);
    let draft = f.draft(room, "keep in original room");

    f.access(2, ALLOWED, DENIED, PEERS);
    assert_eq!(f.destination(room).unwrap().access, TextAccess::Denied);
    assert_eq!(f.send(draft, 1), Err(control::Error::Denied.into()));
    assert_eq!(f.chat.draft_text(draft), Some("keep in original room"));
    assert_eq!(
        f.chat.draft(&f.control, f.scope, side, "other room"),
        Err(WRONG)
    );

    f.submit(1, Intent::Move(SIDE)).unwrap();
    f.scope = f.chat.sync(&f.control).unwrap();
    f.event(Update::Ack(id(1), false)).unwrap();
    f.allow(3);
    assert_eq!(f.destination(room).unwrap().actual_channel, ROOM);
    assert_eq!(f.send(draft, 2), Err(STALE));
    assert_eq!(f.chat.draft_text(draft), Some("keep in original room"));

    let draft = f.draft(room, "keep after placement changes");
    let room_scope = f.scope;
    f.submit(2, Intent::Move(SIDE)).unwrap();
    f.event(Update::Placement(SIDE)).unwrap();
    assert_eq!(f.control.snapshot().view.channel, Some(SIDE));
    assert_eq!(f.destination(side), Err(STALE));
    f.scope = f.chat.sync(&f.control).unwrap();
    for target in [side, Target::Server, Target::Peer(PEER)] {
        assert_eq!(f.destination(target), Err(control::Error::NotReady.into()));
    }
    f.event(Update::Ack(id(2), true)).unwrap();
    f.allow(4);
    assert_eq!(
        f.chat.text_destination(&f.control, room_scope, room),
        Err(STALE)
    );
    assert_eq!(f.destination(side).unwrap().access, TextAccess::Allowed);
    assert_eq!(
        f.destination(room).unwrap().access,
        TextAccess::MembershipRequired
    );
    assert_eq!(f.send(draft, 3), Err(STALE));
    assert_eq!(
        f.chat.draft_text(draft),
        Some("keep after placement changes")
    );
    assert_eq!(f.chat.drafts[&draft].target, room);
    assert!(f.seen.borrow().is_empty());
}

#[test]
fn control_admits_exact_payload_once_and_projects_receipts_for_each_scope() {
    let mut f = Fixture::new();
    let server = f.draft(Target::Server, "  synthetic 🦀\ntext  ");
    assert_eq!(
        f.control.submit(Command {
            schema: control::SCHEMA,
            context: f.control.snapshot().context,
            id: id(1),
            intent: Intent::Send {
                target: Target::Server,
                draft: server,
            },
        }),
        Err(control::Error::WrongTarget)
    );
    assert_eq!(f.send(server, 1), Err(UNKNOWN));
    f.access(1, ALLOWED, DENIED, PEERS);
    let channel = f.draft(Target::Channel(ROOM), "room only");
    let peer = f.draft(Target::Peer(PEER), "one peer only");
    let denied_peer = f.draft(Target::Peer(OTHER), "do not expose");
    assert_eq!(f.send(channel, 1), Err(control::Error::Denied.into()));
    assert_eq!(f.send(denied_peer, 1), Err(control::Error::Denied.into()));
    assert!(f.seen.borrow().is_empty());

    let first = f.send(server, 1).unwrap();
    assert_eq!(f.last().outcome(), Outcome::Pending);
    assert_eq!(
        f.control.snapshot().view.message.unwrap().outcome,
        Outcome::Pending
    );
    assert_eq!(f.chat.acknowledge_attempt(&mut f.control, first), Err(BUSY));
    assert_eq!(f.send(server, 2), Err(WRONG));
    assert_eq!(f.send(peer, 2), Err(BUSY));
    {
        let sent = &f.seen.borrow()[0];
        assert_eq!(sent.text(), "  synthetic 🦀\ntext  ");
        assert_eq!(
            sent.command().intent,
            Intent::Send {
                target: Target::Server,
                draft: server
            }
        );
        assert!(f.chat.payloads.take(sent.command()).is_none());
    }
    f.event(Update::Ack(first.request, true)).unwrap();
    f.chat.sync(&f.control).unwrap();
    assert_eq!(f.last().outcome(), Outcome::Accepted);
    assert_eq!(f.chat.history().count(), 0);
    f.chat.acknowledge_attempt(&mut f.control, first).unwrap();
    assert!(f
        .control
        .terminal_receipts(f.control.snapshot().cursor())
        .unwrap()
        .is_empty());

    f.allow(2);
    let second = f.send(channel, 2).unwrap();
    f.event(Update::Ack(second.request, false)).unwrap();
    let third = f.send(peer, 3).unwrap();
    assert_eq!(f.last().identity(), third);
    assert_eq!(
        f.chat.attempts().map(Attempt::outcome).collect::<Vec<_>>(),
        [Outcome::Denied, Outcome::Pending]
    );
    assert_eq!(
        f.seen.borrow()[1].command().intent,
        Intent::Send {
            target: Target::Channel(ROOM),
            draft: channel
        }
    );
    assert_eq!(
        f.seen.borrow()[2].command().intent,
        Intent::Send {
            target: Target::Peer(PEER),
            draft: peer
        }
    );
}

#[test]
fn lost_ack_and_reconnect_preserve_uncertainty_and_retire_draft_handles() {
    let mut f = Fixture::new();
    f.allow(1);
    let timed_out = f.draft(Target::Peer(PEER), "first try");
    let disconnected = f.draft(Target::Server, "another message");
    let stale = f.draft(Target::Peer(PEER), "draft from old epoch");
    let first = f.send(timed_out, 1).unwrap();
    f.clock.0.set(ACK_TIMEOUT_MS);
    f.control.tick();
    assert_eq!(
        f.event(Update::Ack(first.request, true)),
        Err(control::Error::WrongTarget)
    );
    assert_eq!(f.send(timed_out, 2), Err(WRONG));
    let second = f.send(disconnected, 2).unwrap();
    f.event(Update::Lost).unwrap();
    f.scope = f
        .chat
        .reconnect(
            &mut f.control,
            Context::new(f.keys.server, f.keys.identity, id(2)),
            ROOM,
            &f.keys,
        )
        .unwrap();
    assert_eq!(
        f.chat.attempts().map(Attempt::outcome).collect::<Vec<_>>(),
        [Outcome::Uncertain, Outcome::Uncertain]
    );
    assert_eq!(f.chat.draft_text(stale), Some("draft from old epoch"));
    assert_eq!(f.send(stale, 1), Err(STALE));
    assert_eq!(f.send(disconnected, 2), Err(WRONG));
    f.allow(1);
    let fresh = f.draft(Target::Server, "fresh choice");
    let third = f.send(fresh, 1).unwrap();
    assert_ne!(first.context, third.context);
    assert_eq!(
        f.control
            .update(first.context, 99, Update::Ack(first.request, true)),
        Err(control::Error::Stale)
    );
    assert_eq!(f.last().outcome(), Outcome::Pending);
    f.event(Update::Ack(third.request, true)).unwrap();
    f.chat.sync(&f.control).unwrap();
    assert_eq!(f.last().outcome(), Outcome::Accepted);
    f.chat.acknowledge_attempt(&mut f.control, second).unwrap();
    assert_eq!(
        f.chat.attempts.front().unwrap().outcome(),
        Outcome::Uncertain
    );
    assert_eq!(f.seen.borrow().len(), 3);
}

#[test]
fn placement_round_trip_and_control_history_gap_invalidate_old_drafts() {
    let mut f = Fixture::new();
    f.allow(1);
    let sending = f.draft(Target::Channel(ROOM), "pending room message");
    let unsent = f.draft(Target::Channel(ROOM), "saved in room");
    let first = f.send(sending, 1).unwrap();
    let old = f.scope;
    f.event(Update::Placement(SIDE)).unwrap();
    f.event(Update::Placement(ROOM)).unwrap();
    f.allow(2);
    assert_ne!(f.scope, old);
    assert_eq!(f.last().outcome(), Outcome::Uncertain);
    assert_eq!(f.last().identity(), first);
    assert_eq!(f.send(unsent, 2), Err(STALE));
    assert_eq!(
        f.chat.receive(
            &f.control,
            old,
            id(3),
            Incoming {
                sender: PEER,
                recipient: Target::Channel(ROOM),
                text: "old placement",
                echo: None,
            }
        ),
        Err(STALE)
    );

    let fresh = f.draft(Target::Channel(ROOM), "draft before history overflow");
    for index in 0..=control::HISTORY {
        f.event(Update::MicPermission(index % 2 == 0)).unwrap();
    }
    assert_eq!(f.send(fresh, 2), Err(STALE));
    assert_eq!(f.seen.borrow().len(), 1);
}

#[test]
fn unrelated_control_revisions_keep_draft_but_other_controls_cannot_use_it() {
    let mut f = Fixture::new();
    f.allow(1);
    let handle = f.draft(Target::Peer(PEER), "same scope");
    assert_eq!(
        f.chat.send(&mut Fixture::new().control, handle, id(1)),
        Err(STALE)
    );
    assert_eq!(
        f.chat
            .send(&mut Fixture::with_identity(id(3)).control, handle, id(1)),
        Err(STALE)
    );
    f.event(Update::MicPermission(true)).unwrap();
    f.event(Update::Interrupted).unwrap();
    f.send(handle, 1).unwrap();
}

#[test]
fn incoming_membership_checks_and_sequence_recovery_fail_closed() {
    let mut f = Fixture::new();
    f.allow(1);
    assert_eq!(
        f.receive(2, OTHER, Target::Channel(ROOM), "wrong room", None),
        Err(WRONG)
    );
    assert_eq!(
        f.receive(2, PEER, Target::Channel(ROOM), "replay", None),
        Err(DUPLICATE)
    );
    assert_eq!(
        f.receive(3, PEER, Target::Channel(SIDE), "non-current room", None),
        Err(WRONG)
    );
    assert_eq!(
        f.receive(4, PEER, Target::Peer(OTHER), "not addressed to local", None),
        Err(WRONG)
    );
    assert_eq!(
        f.receive(5, id(99), Target::Server, "unknown sender", None),
        Err(WRONG)
    );
    f.receive(6, PEER, Target::Peer(LOCAL), "private", None)
        .unwrap();
    assert_eq!(
        f.chat.history.back().unwrap().conversation(),
        Target::Peer(PEER)
    );
    assert_eq!(
        f.receive(8, PEER, Target::Server, "gap", None),
        Err(Error::Gap)
    );
    let draft = f.draft(Target::Server, "waiting for recovery");
    assert_eq!(f.send(draft, 1), Err(UNKNOWN));
    assert_eq!(
        f.receive(9, PEER, Target::Server, "unknown", None),
        Err(UNKNOWN)
    );
    assert_eq!(
        f.chat.replace_membership(
            &f.control,
            f.scope,
            id(10),
            Membership {
                local: OTHER,
                peers: &[],
                send_server: ALLOWED,
                send_channel: ALLOWED,
            }
        ),
        Err(Error::InvalidMembership)
    );
    assert_eq!(
        f.receive(11, PEER, Target::Server, "still unknown", None),
        Err(UNKNOWN)
    );
    f.allow(12);
    f.receive(13, PEER, Target::Channel(ROOM), "restored", None)
        .unwrap();
    f.chat
        .invalidate_membership(&f.control, f.scope, id(14))
        .unwrap();
    assert_eq!(f.send(draft, 1), Err(UNKNOWN));
    f.access(20, DENIED, ALLOWED, &[]);
    assert_eq!(f.send(draft, 1), Err(control::Error::Denied.into()));
    let offline = f.draft(Target::Peer(PEER), "offline peer");
    assert_eq!(f.send(offline, 1), Err(WRONG));
    assert_eq!(
        f.receive(21, PEER, Target::Peer(LOCAL), "no longer visible", None),
        Err(WRONG)
    );
    assert_eq!(
        f.chat.history().map(Message::sequence).collect::<Vec<_>>(),
        [id(6), id(13)]
    );
}

#[test]
fn echo_requires_explicit_exact_correlation_and_does_not_complete_the_write() {
    let mut f = Fixture::new();
    f.allow(1);
    let draft = f.draft(Target::Peer(PEER), "synthetic echo");
    let receipt = f.send(draft, 1).unwrap();
    f.receive(2, LOCAL, Target::Peer(PEER), "synthetic echo", None)
        .unwrap();
    assert_eq!(f.last().echo_sequence(), None);
    assert_eq!(
        f.receive(
            3,
            PEER,
            Target::Peer(LOCAL),
            "synthetic echo",
            Some(receipt)
        ),
        Err(WRONG)
    );
    assert_eq!(
        f.receive(4, LOCAL, Target::Server, "synthetic echo", Some(receipt)),
        Err(WRONG)
    );
    assert_eq!(
        f.receive(
            5,
            LOCAL,
            Target::Peer(PEER),
            "different text",
            Some(receipt)
        ),
        Err(WRONG)
    );
    f.receive(
        6,
        LOCAL,
        Target::Peer(PEER),
        "synthetic echo",
        Some(receipt),
    )
    .unwrap();
    assert_eq!(f.last().echo_sequence(), Some(id(6)));
    assert_eq!(f.chat.history.back().unwrap().echo(), Some(receipt));
    assert_eq!(f.last().outcome(), Outcome::Pending);
    f.clock.0.set(ACK_TIMEOUT_MS);
    f.control.tick();
    assert_eq!(
        f.receive(
            7,
            LOCAL,
            Target::Peer(PEER),
            "synthetic echo",
            Some(receipt)
        ),
        Err(DUPLICATE)
    );
    assert_eq!(f.last().outcome(), Outcome::Uncertain);
    f.chat.acknowledge_attempt(&mut f.control, receipt).unwrap();
    assert_eq!(
        f.receive(
            8,
            LOCAL,
            Target::Peer(PEER),
            "synthetic echo",
            Some(receipt)
        ),
        Err(DUPLICATE)
    );
    assert_eq!(f.chat.history().count(), 2);
}

#[test]
fn timed_out_private_echo_correlates_on_either_side_of_receipt_release() {
    for release_before_echo in [false, true] {
        let mut f = Fixture::new();
        f.allow(1);
        let text = "private late echo";
        let draft = f.draft(Target::Peer(PEER), text);
        let receipt = f.send(draft, 1).unwrap();

        f.clock.0.set(ACK_TIMEOUT_MS);
        f.control.tick();
        f.chat.sync(&f.control).unwrap();
        assert_eq!(f.last().outcome(), Outcome::Uncertain);
        assert_eq!(f.last().echo_sequence(), None);
        assert_eq!(f.chat.history().count(), 0);

        if release_before_echo {
            f.chat.acknowledge_attempt(&mut f.control, receipt).unwrap();
        }
        assert_eq!(f.chat.accepted_without_echo().count(), 0);
        assert_eq!(
            f.receive(2, PEER, Target::Peer(LOCAL), text, Some(receipt)),
            Err(WRONG)
        );
        assert_eq!(
            f.receive(3, LOCAL, Target::Peer(OTHER), text, Some(receipt)),
            Err(WRONG)
        );
        assert_eq!(
            f.receive(4, LOCAL, Target::Peer(PEER), "changed", Some(receipt)),
            Err(WRONG)
        );
        assert_eq!(f.chat.history().count(), 0);
        assert_eq!(
            f.receive(5, LOCAL, Target::Peer(PEER), text, Some(receipt)),
            Ok(()),
            "release_before_echo = {release_before_echo}"
        );
        if !release_before_echo {
            assert_eq!(f.last().outcome(), Outcome::Uncertain);
            assert_eq!(f.last().echo_sequence(), Some(id(5)));
            f.chat.acknowledge_attempt(&mut f.control, receipt).unwrap();
        }
        assert_eq!(f.chat.attempts().count(), 0);
        assert_eq!(f.chat.accepted_without_echo().count(), 0);
        assert_eq!(f.chat.history().next().unwrap().echo(), Some(receipt));
        assert_eq!(
            f.receive(6, LOCAL, Target::Peer(PEER), text, Some(receipt)),
            Err(DUPLICATE)
        );
        assert_eq!(f.chat.history().count(), 1);
        assert_eq!(f.send(draft, 2), Err(WRONG));
        assert_eq!(f.seen.borrow().len(), 1);
    }
}

#[test]
fn released_uncertain_echoes_are_bounded_independently_and_cannot_replay() {
    let mut f = Fixture::new();
    f.allow(1);
    let peer = Target::Peer(PEER);
    let accepted = f.draft(peer, "accepted");
    let accepted = f.send(accepted, 1).unwrap();
    f.event(Update::Ack(accepted.request, true)).unwrap();
    f.chat
        .acknowledge_attempt(&mut f.control, accepted)
        .unwrap();

    let text = "uncertain";
    let mut ids = Vec::new();
    for request in 2..=MAX_HISTORY as u64 + 2 {
        let draft = f.draft(peer, text);
        let receipt = f.send(draft, request).unwrap();
        f.clock.0.set((request - 1) * ACK_TIMEOUT_MS);
        f.control.tick();
        f.chat.acknowledge_attempt(&mut f.control, receipt).unwrap();
        ids.push(receipt);
    }
    assert_eq!(f.chat.attempts().count(), 0);
    assert_eq!(
        f.chat
            .accepted_without_echo()
            .map(Attempt::identity)
            .collect::<Vec<_>>(),
        [accepted]
    );
    assert_eq!(f.receive(2, LOCAL, peer, text, Some(ids[0])), Err(UNKNOWN));
    f.receive(3, LOCAL, peer, text, Some(ids[1])).unwrap();
    f.receive(4, LOCAL, peer, "accepted", Some(accepted))
        .unwrap();
    for sequence in 5..5 + MAX_HISTORY as u64 {
        f.receive(sequence, PEER, Target::Server, "history filler", None)
            .unwrap();
    }
    assert_eq!(
        f.receive(5 + MAX_HISTORY as u64, LOCAL, peer, text, Some(ids[1])),
        Err(UNKNOWN)
    );
    assert!(f.chat.history().all(|message| message.echo().is_none()));
    assert_eq!(f.seen.borrow().len(), ids.len() + 1);
}

#[test]
fn released_uncertain_echoes_cannot_cross_a_reconnect_with_reused_request_ids() {
    let mut f = Fixture::new();
    f.allow(1);
    let peer = Target::Peer(PEER);
    let text = "same private text";
    let draft = f.draft(peer, text);
    let old = f.send(draft, 1).unwrap();
    f.clock.0.set(ACK_TIMEOUT_MS);
    f.control.tick();
    f.chat.acknowledge_attempt(&mut f.control, old).unwrap();
    let draft = f.draft(peer, text);
    let interrupted = f.send(draft, 2).unwrap();
    f.event(Update::Lost).unwrap();
    f.scope = f
        .chat
        .reconnect(
            &mut f.control,
            Context::new(f.keys.server, f.keys.identity, id(2)),
            ROOM,
            &f.keys,
        )
        .unwrap();
    f.chat
        .acknowledge_attempt(&mut f.control, interrupted)
        .unwrap();
    assert!(f.chat.uncertain.is_empty());

    f.allow(1);
    let draft = f.draft(peer, text);
    let fresh = f.send(draft, 1).unwrap();
    assert_eq!(old.request, fresh.request);
    assert_ne!(old.context, fresh.context);
    assert_eq!(f.receive(2, LOCAL, peer, text, Some(old)), Err(WRONG));
    assert_eq!(
        f.receive(3, LOCAL, peer, text, Some(interrupted)),
        Err(WRONG)
    );
    assert_eq!(f.chat.history().count(), 0);
    f.receive(4, LOCAL, peer, text, Some(fresh)).unwrap();
    assert_eq!(f.chat.history().next().unwrap().echo(), Some(fresh));
    assert_eq!(f.last().outcome(), Outcome::Pending);
    assert_eq!(f.seen.borrow().len(), 3);
}

#[test]
fn failed_enqueue_after_handoff_keeps_uncertainty_and_never_retries() {
    let mut f = Fixture::new();
    f.allow(1);
    let handle = f.draft(Target::Server, "ambiguous enqueue");
    f.fail.set(Some(control::Error::Closed));
    assert_eq!(f.send(handle, 1), Err(Error::HandoffUncertain));
    assert_eq!(f.control.snapshot().view.phase, Phase::Reconnecting);
    assert_eq!(f.control.snapshot().view.message, None);
    assert_eq!(f.last().outcome(), Outcome::Uncertain);
    assert_eq!(f.send(handle, 2), Err(WRONG));
    assert_eq!(f.seen.borrow().len(), 1);
}

#[test]
fn busy_after_taking_text_retires_request_before_transfer_can_reuse_it() {
    let mut f = Fixture::new();
    f.allow(1);
    let handle = f.draft(Target::Server, "busy after handoff");
    f.fail.set(Some(control::Error::Busy));
    assert_eq!(f.send(handle, 1), Err(Error::HandoffUncertain));
    assert_eq!(f.last().outcome(), Outcome::Uncertain);
    assert_eq!(f.chat.draft_text(handle), None);
    assert_eq!(f.send(handle, 2), Err(WRONG));
    let before = f.control.snapshot();
    assert_eq!(before.view.phase, Phase::Ready);
    assert_eq!(before.view.message, None);
    let transfer = Command {
        schema: control::SCHEMA,
        context: before.context,
        id: id(1),
        intent: Intent::Transfer {
            channel: ROOM,
            file: id(50),
        },
    };
    let reuse = f.control.submit(transfer);
    let delayed = f.event(Update::Ack(id(1), true));
    assert_eq!(delayed, Err(control::Error::WrongTarget));
    assert_eq!(reuse, Err(control::Error::Duplicate));
    assert_eq!(f.control.snapshot().view.transfer, None);

    f.control
        .submit(Command {
            id: id(2),
            ..transfer
        })
        .unwrap();
    assert_eq!(
        f.event(Update::Ack(id(1), true)),
        Err(control::Error::WrongTarget)
    );
    assert_eq!(
        f.control.snapshot().view.transfer.unwrap().outcome,
        Outcome::Pending
    );
    f.event(Update::Ack(id(2), true)).unwrap();
    assert_eq!(
        f.control.snapshot().view.transfer.unwrap().outcome,
        Outcome::Accepted
    );
    assert_eq!(f.seen.borrow().len(), 1);
}

#[test]
fn released_private_echo_cannot_replay_after_history_eviction() {
    let mut f = Fixture::new();
    f.allow(1);
    let text = "private echo to evict";
    let draft = f.draft(Target::Peer(PEER), text);
    let receipt = f.send(draft, 1).unwrap();
    f.receive(2, LOCAL, Target::Peer(PEER), text, Some(receipt))
        .unwrap();
    f.event(Update::Ack(receipt.request, true)).unwrap();
    f.chat.acknowledge_attempt(&mut f.control, receipt).unwrap();
    for sequence in 3..3 + MAX_HISTORY as u64 {
        f.receive(sequence, PEER, Target::Server, "history filler", None)
            .unwrap();
    }
    assert!(!f
        .chat
        .history()
        .any(|message| message.echo() == Some(receipt)));
    assert_eq!(
        f.receive(
            3 + MAX_HISTORY as u64,
            LOCAL,
            Target::Peer(PEER),
            text,
            Some(receipt)
        ),
        Err(UNKNOWN)
    );
    assert_eq!(f.chat.history().count(), MAX_HISTORY);
    assert!(f
        .chat
        .history()
        .all(|message| message.conversation() == Target::Server));
}

#[test]
fn accepted_text_survives_receipt_release_until_an_exact_echo_arrives() {
    let mut f = Fixture::new();
    f.allow(1);
    let text = "private text with no echo";
    let denied = f.draft(Target::Peer(PEER), text);
    let denied = f.send(denied, 1).unwrap();
    f.event(Update::Ack(denied.request, false)).unwrap();
    f.chat.acknowledge_attempt(&mut f.control, denied).unwrap();
    assert_eq!(
        f.receive(2, LOCAL, Target::Server, text, Some(denied)),
        Err(UNKNOWN)
    );

    let lost_echo = f.draft(Target::Peer(PEER), text);
    let lost_echo = f.send(lost_echo, 2).unwrap();
    f.event(Update::Ack(lost_echo.request, true)).unwrap();
    f.chat.sync(&f.control).unwrap();
    assert_eq!(f.last().outcome(), Outcome::Accepted);
    assert_eq!(f.last().echo_sequence(), None);
    f.chat
        .acknowledge_attempt(&mut f.control, lost_echo)
        .unwrap();
    assert_eq!(f.chat.accepted_without_echo().count(), 1);
    assert_eq!(
        f.chat
            .accepted_without_echo()
            .next()
            .unwrap()
            .payload()
            .text(),
        text
    );
    assert_eq!(
        f.receive(3, LOCAL, Target::Server, text, Some(lost_echo)),
        Err(WRONG)
    );
    let unknown = ReceiptId {
        request: id(3),
        ..lost_echo
    };
    assert_eq!(
        f.receive(4, LOCAL, Target::Server, text, Some(unknown)),
        Err(UNKNOWN)
    );
    assert_eq!(f.chat.history().count(), 0);
    assert_eq!(
        f.receive(5, LOCAL, Target::Peer(PEER), "changed", Some(lost_echo)),
        Err(WRONG)
    );
    assert_eq!(
        f.receive(6, PEER, Target::Peer(LOCAL), text, Some(lost_echo)),
        Err(WRONG)
    );
    assert_eq!(f.chat.accepted_without_echo().count(), 1);
    f.receive(7, LOCAL, Target::Peer(PEER), text, Some(lost_echo))
        .unwrap();
    assert_eq!(f.chat.accepted_without_echo().count(), 0);
    assert_eq!(f.chat.history().count(), 1);
    assert_eq!(f.chat.history().next().unwrap().echo(), Some(lost_echo));
    assert_eq!(
        f.receive(8, LOCAL, Target::Peer(PEER), text, Some(lost_echo)),
        Err(DUPLICATE)
    );
    f.receive(9, PEER, Target::Peer(LOCAL), "uncorrelated inbound", None)
        .unwrap();
}

#[test]
fn two_owners_exchange_private_payloads_without_sharing_receipt_state() {
    let mut a = Fixture::new();
    let mut b = Fixture::with_identity(id(3));
    a.allow(1);
    b.chat
        .replace_membership(
            &b.control,
            b.scope,
            id(1),
            Membership {
                local: PEER,
                peers: &[Peer {
                    uid: LOCAL,
                    channel: Some(ROOM),
                    send_private: ALLOWED,
                }],
                send_server: ALLOWED,
                send_channel: ALLOWED,
            },
        )
        .unwrap();
    fn exchange(from: &mut Fixture, uid: Id, to: &mut Fixture, peer: Id, body: &str) {
        let draft = from.draft(Target::Peer(peer), body);
        let receipt = from.send(draft, 1).unwrap();
        let payload = from.seen.borrow_mut().pop().unwrap();
        let Intent::Send { target, .. } = payload.command().intent else {
            panic!("expected chat")
        };
        to.receive(2, uid, target, payload.text(), None).unwrap();
        let incoming = to.chat.history().last().unwrap();
        assert_eq!(incoming.sender(), uid);
        assert_eq!(incoming.conversation(), Target::Peer(uid));
        assert_eq!(incoming.text(), body);
        assert_eq!(incoming.echo(), None);
        assert_eq!(from.last().outcome(), Outcome::Pending);
        from.event(Update::Ack(receipt.request, true)).unwrap();
        from.chat
            .acknowledge_attempt(&mut from.control, receipt)
            .unwrap();
        assert_eq!(
            from.chat
                .accepted_without_echo()
                .next()
                .unwrap()
                .payload()
                .text(),
            body
        );
    }
    exchange(&mut a, LOCAL, &mut b, PEER, "ready?");
    exchange(&mut b, PEER, &mut a, LOCAL, "ready");
    assert_eq!(a.chat.history().count(), 1);
    assert_eq!(b.chat.history().count(), 1);
}

#[test]
fn accepted_messages_without_server_echo_are_bounded_and_never_replayed() {
    let mut f = Fixture::new();
    f.allow(1);
    let mut ids = Vec::new();
    for request in 1..=MAX_HISTORY as u64 + 1 {
        let draft = f.draft(Target::Server, "accepted");
        let receipt = f.send(draft, request).unwrap();
        ids.push(receipt);
        f.event(Update::Ack(receipt.request, true)).unwrap();
        f.chat.acknowledge_attempt(&mut f.control, receipt).unwrap();
    }
    assert_eq!(f.chat.attempts().count(), 0);
    assert_eq!(f.chat.accepted_without_echo().count(), MAX_HISTORY);
    assert_eq!(
        f.receive(2, LOCAL, Target::Server, "accepted", Some(ids[0])),
        Err(UNKNOWN)
    );
    f.receive(3, LOCAL, Target::Server, "accepted", Some(ids[1]))
        .unwrap();
    assert_eq!(f.chat.accepted_without_echo().count(), MAX_HISTORY - 1);
    assert_eq!(f.seen.borrow().len(), ids.len());
}

#[test]
fn enqueue_success_without_taking_text_keeps_draft_and_never_publishes_pending() {
    let keys = MockKey {
        server: id(1),
        identity: id(2),
        locked: false,
    };
    let mut control = Control::ready(
        Context::new(keys.server, keys.identity, id(1)),
        ROOM,
        &keys,
        MockTransport::default(),
        MockAudio::default(),
        Time::default(),
    )
    .unwrap();
    let payloads = Payloads::default();
    let mut chat = Chat::new(&control, payloads.clone());
    let scope = chat.sync(&control).unwrap();
    chat.replace_membership(
        &control,
        scope,
        id(1),
        Membership {
            local: LOCAL,
            peers: PEERS,
            send_server: ALLOWED,
            send_channel: ALLOWED,
        },
    )
    .unwrap();
    let text = "draft retained after invalid acceptance";
    let draft = chat.draft(&control, scope, Target::Server, text).unwrap();
    let before = control.snapshot();
    // More submissions than MockTransport's queue capacity, to verify cleanup.
    for request in 1..=17 {
        assert_eq!(chat.send(&mut control, draft, id(request)), Err(UNKNOWN));
        assert_eq!(control.snapshot().cursor(), before.cursor());
        assert_eq!(control.snapshot().view.message, None);
        assert_eq!(chat.draft_text(draft), Some(text));
        assert_eq!(chat.attempts().count(), 0);
        assert!(payloads
            .take(Command {
                schema: control::SCHEMA,
                context: before.context,
                id: id(request),
                intent: Intent::Send {
                    target: Target::Server,
                    draft
                },
            })
            .is_none());
    }
    assert_eq!(
        control.submit(Command {
            schema: control::SCHEMA,
            context: before.context,
            id: id(17),
            intent: Intent::Transfer {
                channel: ROOM,
                file: id(50)
            },
        }),
        Err(control::Error::Duplicate)
    );
    assert_eq!(
        control.update(before.context, 1, Update::Ack(id(17), true)),
        Err(control::Error::WrongTarget)
    );
    assert!(chat.discard_draft(draft));
}

#[test]
fn buffers_are_bounded_and_debug_redacts_message_content() {
    let mut f = Fixture::new();
    f.allow(1);
    let text = "private synthetic 🦀";
    for invalid in ["", "nul\0", &"🦀".repeat(MAX_TEXT_BYTES / 4 + 1)] {
        assert_eq!(
            f.chat.draft(&f.control, f.scope, Target::Server, invalid),
            Err(Error::InvalidText)
        );
    }
    let mut handles = Vec::new();
    for _ in 0..MAX_DRAFTS {
        handles.push(f.draft(Target::Server, text));
    }
    assert_eq!(
        f.chat.draft(&f.control, f.scope, Target::Server, text),
        Err(BUSY)
    );
    assert!(f.chat.discard_draft(handles.pop().unwrap()));
    for request in 1..=MAX_ATTEMPTS as u64 {
        let handle = handles
            .pop()
            .unwrap_or_else(|| f.draft(Target::Server, text));
        f.send(handle, request).unwrap();
        f.event(Update::Ack(id(request), true)).unwrap();
    }
    let blocked = f.draft(Target::Server, text);
    assert_eq!(f.send(blocked, MAX_ATTEMPTS as u64 + 1), Err(BUSY));
    assert_eq!(f.chat.draft_text(blocked), Some(text));
    let earliest = f.chat.attempts().next().unwrap().identity();
    f.chat
        .acknowledge_attempt(&mut f.control, earliest)
        .unwrap();
    f.send(blocked, MAX_ATTEMPTS as u64 + 1).unwrap();

    for sequence in 2..=(MAX_HISTORY as u64 + 3) {
        f.receive(sequence, PEER, Target::Server, text, None)
            .unwrap();
    }
    assert_eq!(f.chat.history().count(), MAX_HISTORY);
    assert_eq!(f.chat.history().next().unwrap().sequence(), id(4));
    assert_eq!(
        f.receive(2, PEER, Target::Server, text, None),
        Err(DUPLICATE)
    );
    let message = f.chat.history().next().unwrap();
    assert_eq!(message.text(), text);
    assert_eq!(message.sender(), PEER);
    assert_eq!(message.context(), f.control.snapshot().context);
    for debug in [
        format!("{:?}", f.chat),
        format!("{message:?}"),
        format!("{:?}", f.last()),
        format!("{:?}", f.last().payload()),
    ] {
        assert!(!debug.contains(text));
    }
}
