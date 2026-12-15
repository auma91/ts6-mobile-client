use super::*;
use std::num::{NonZeroU16, NonZeroU64};
use ts6_audio::{capture_source, CaptureRegistrations, FRAME_SAMPLES};
use ts6_session::{
    control::{Capability, Command, Context, Evidence, Intent, Permissions, Update, SCHEMA},
    ports::mock::{FakeClock, MockKey, MockTransport},
    roster::{
        decoder::{EnterViewBatch, EnterViewCommand},
        DisplayName, Member, Stamp, TalkPower,
    },
};

type Session = Control<MockTransport, CaptureSource, FakeClock>;

const IN: Position = Position {
    generation: 0x1020_3040,
    packet_id: 0x1234,
};
const OUT: Position = Position {
    generation: 0x0102_0304,
    packet_id: u16::MAX,
};
const ROOM: NonZeroU64 = id(10);
const LOCAL: NonZeroU16 = NonZeroU16::new(0x5678).unwrap();
const REMOTE: NonZeroU16 = NonZeroU16::new(0x4321).unwrap();
const OTHER_SLOT: NonZeroU16 = NonZeroU16::new(0x4322).unwrap();
const SPEAKER: MemberId = MemberId(id(200));
const OTHER: MemberId = MemberId(id(300));
const PCM: PcmFrame = [30; FRAME_SAMPLES];
const BURST: Burst = Burst {
    generation: id(42),
    first_sequence: 0xabcc,
};

// Existing synthetic directional vectors from the command framing lab.
const CLIENT: &str = "5151811c19d623abffff5678007e26ed031bd17eb0ec97aceef40644d2da6a172be9c03f";
const CLIENT_END: &str = "634bb3a634f10bce0000567800a06c0d";
const SERVER: &str = "d21834570d1023f7123400d9dc27c71c112a0a217d93f51f681537c1b5ba763c45b06ecb";
const SERVER_END: &str = "760d65aacdc63bb71235008a8560646d";

const fn id(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn frames() -> VoiceFrames {
    VoiceFrames::new(std::array::from_fn(|i| i as u8).into(), LOCAL, IN, OUT)
}

fn member(id: MemberId) -> Member {
    Member {
        id,
        channel: ROOM,
        name: DisplayName::new("Synthetic member").unwrap(),
        talk_power: TalkPower::Unknown,
    }
}

struct Fixture {
    control: Session,
    roster: Roster,
    registrations: CaptureRegistrations,
}

impl Fixture {
    fn new() -> Self {
        let context = Context::new(id(1), id(2), id(3));
        let (source, registrations) = capture_source();
        let control = Control::ready(
            context,
            ROOM,
            &Self::key(context),
            MockTransport::default(),
            source,
            FakeClock::default(),
        )
        .unwrap();
        let mut fixture = Self {
            roster: Roster::new(&control),
            control,
            registrations,
        };
        fixture.observe();
        fixture
    }

    fn key(context: Context) -> MockKey {
        MockKey {
            server: context.server,
            identity: context.identity,
            locked: false,
        }
    }

    fn observe(&mut self) {
        let context = self.local().context;
        self.control
            .replace_tree(
                context,
                1,
                &[ts6_session::control::Room {
                    id: ROOM,
                    parent: None,
                    locked: false,
                    visible: None,
                }],
            )
            .unwrap();
        self.control
            .update(
                context,
                2,
                Update::Permissions(
                    ROOM,
                    Permissions {
                        talk: Capability::Available(Evidence::Synthetic),
                        ..Permissions::default()
                    },
                ),
            )
            .unwrap();
        self.control
            .update(context, 3, Update::MicPermission(true))
            .unwrap();
        self.replace_members(1);
    }

    fn replace_members(&mut self, sequence: u64) -> Stamp {
        let local = self.local().member;
        let stamp = Stamp {
            cursor: self.control.snapshot().cursor(),
            sequence: id(sequence),
        };
        self.roster
            .replace(
                &self.control,
                stamp,
                local,
                &[member(local), member(SPEAKER), member(OTHER)],
            )
            .unwrap();
        stamp
    }

    fn observe_slots(
        &mut self,
        sequence: u64,
        local_slot: NonZeroU16,
        remote_slot: NonZeroU16,
        other_slot: NonZeroU16,
    ) -> Stamp {
        let stamp = Stamp {
            cursor: self.control.snapshot().cursor(),
            sequence: id(sequence),
        };
        let local_member = self.local().member;
        let payload = format!(
            "notifycliententerview clid={local_slot} ctid=10 client_nickname=Local client_type=0 client_unique_identifier=local|\
             clid={remote_slot} ctid=10 client_nickname=Remote client_type=0 client_unique_identifier=remote|\
             clid={other_slot} ctid=10 client_nickname=Other client_type=0 client_unique_identifier=other"
        );
        self.roster
            .replace_from_enter_view(
                &self.control,
                EnterViewBatch {
                    stamp,
                    local_slot,
                    local_member,
                },
                [EnterViewCommand {
                    stamp,
                    payload: payload.as_bytes(),
                }],
                |uid| match uid {
                    "local" => Some(local_member),
                    "remote" => Some(SPEAKER),
                    "other" => Some(OTHER),
                    _ => None,
                },
            )
            .unwrap();
        stamp
    }

    fn local(&self) -> LocalSlot {
        LocalSlot {
            context: self.control.snapshot().context,
            slot: LOCAL,
            member: MemberId(id(100)),
        }
    }

    fn binding(&self) -> Binding {
        let epoch = self.local().context.epoch.get();
        Binding {
            session: 100 + epoch,
            epoch,
            peer: ([192, 0, 2, 1], 9987).into(),
        }
    }

    fn scope(&mut self) -> wire::Scope {
        let local = self.local();
        Room::current(&self.control, &mut self.roster, local)
            .unwrap()
            .scope()
    }

    fn press(&mut self) -> (ts6_audio::CaptureCallback, CaptureSender) {
        let state = self.control.snapshot();
        self.control
            .submit(Command {
                schema: SCHEMA,
                context: state.context,
                id: id(1),
                intent: Intent::Press(state.view.capture_generation),
            })
            .unwrap();
        self.registrations.take().unwrap()
    }

    fn reconnect(&mut self) {
        let old = self.local().context;
        self.control.update(old, 4, Update::Lost).unwrap();
        let candidate = Context::new(old.server, old.identity, id(old.epoch.get() + 1));
        self.control
            .reconnect(candidate, ROOM, &Self::key(candidate))
            .unwrap();
        self.roster = Roster::new(&self.control);
        self.observe();
    }
}

fn record<'a>(
    binding: Binding,
    datagram: &'a [u8],
    position: Position,
    scope: wire::Scope,
    roster_stamp: Stamp,
) -> PacketEvidence<'a> {
    PacketEvidence {
        binding,
        datagram,
        position,
        origin: PacketOrigin {
            scope,
            room: ROOM,
            sender: SPEAKER,
            slot: REMOTE,
        },
        roster_stamp,
        burst: BURST,
    }
}

fn incoming<'a>(
    binding: Binding,
    datagram: &'a [u8],
    evidence: Option<PacketEvidence<'a>>,
) -> ReceivedVoice<'a> {
    ReceivedVoice {
        binding,
        source: binding.peer,
        datagram,
        evidence,
    }
}

#[test]
fn construction_rejects_framing_assigned_to_a_different_local_slot() {
    let f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let crossed = VoiceFrames::new([0x5a; 64].into(), REMOTE, IN, OUT);
    assert_eq!(
        Media::new(binding, f.local(), &live, crossed).err(),
        Some(Error::LocalSlotMismatch)
    );
}

#[test]
fn real_capture_seals_audio_and_end_with_the_same_inner_and_parent_ids_at_wrap() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let (mut input, mut sender) = f.press();
    assert_eq!(input.capture(&PCM, 0), 1);
    let audio: Vec<_> = (0x80..=0x93).collect();
    assert_eq!(
        media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut sender,
            &FakeClock::default(),
            |pcm, output| {
                assert_eq!(pcm, &PCM);
                output[..audio.len()].copy_from_slice(&audio);
                Some(audio.len())
            },
            |target, datagram| {
                assert!(target == binding);
                assert_eq!(datagram, bytes(CLIENT));
                Err::<(), _>("synthetic write failure")
            },
        ),
        Ok(Some(Err("synthetic write failure")))
    );
    assert_eq!(
        media.transmit_capture_end(&f.control, &mut f.roster, &sender, |target, datagram| {
            assert!(target == binding);
            assert_eq!(datagram, bytes(CLIENT_END));
        }),
        Ok(Some(()))
    );
}

#[test]
fn withdrawal_during_encoding_revokes_the_original_capture_and_queued_pcm() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let (mut input, mut sender) = f.press();
    assert_eq!(input.capture(&PCM, 0), 1);
    assert_eq!(input.capture(&PCM, 20), 1);
    assert_eq!(
        media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut sender,
            &FakeClock::default(),
            |_, output| {
                live.set(None);
                output[0] = 1;
                Some(1)
            },
            |_, _| panic!("withdrawn binding"),
        ),
        Err(Error::Inactive)
    );
    assert!(sender.is_closed());
    assert_eq!(input.capture(&PCM, 40), 0);
    assert_eq!(
        sender.transmit_next(&f.control, 40, |_, _| panic!("revoked PCM")),
        None::<()>
    );
    live.set(Some(binding));
    assert_eq!(
        media.transmit_capture_end(&f.control, &mut f.roster, &sender, |_, _| {
            panic!("retired binding")
        }),
        Err(Error::Inactive)
    );
}

#[test]
fn final_write_checks_ring_liveness_after_sealing() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let local = f.local();
    let mut media = Media::new(binding, local, &live, frames()).unwrap();
    let (input, sender) = f.press();
    let frames = &mut media.live(f.control.snapshot()).unwrap().frames;
    let room = Room::current(&f.control, &mut f.roster, local).unwrap();
    let sealed = room.transmit_capture_end(&f.control, &sender, OUT.packet_id, |payload| {
        frames.seal(payload)
    });
    assert!(matches!(sealed, Ok(Some(Ok(_)))));
    drop(input);
    assert!(f.control.snapshot().view.microphone_open);
    assert_eq!(
        media.send_sealed(f.control.snapshot(), &sender, sealed, |_, _| {
            panic!("capture closed after sealing")
        }),
        Ok(None::<()>)
    );
}

#[test]
fn reconnect_retires_the_old_media_and_old_capture_even_after_a_fresh_press() {
    let mut f = Fixture::new();
    let live = Cell::new(Some(f.binding()));
    let mut old_media = Media::new(f.binding(), f.local(), &live, frames()).unwrap();
    let (mut old_input, mut old_sender) = f.press();
    assert_eq!(
        old_media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut old_sender,
            &FakeClock::default(),
            |_, _| panic!("no queued capture"),
            |_, _| panic!("no queued capture"),
        ),
        Ok(None::<()>)
    );
    assert_eq!(old_input.capture(&PCM, 0), 1);
    f.reconnect();
    let (mut new_input, new_sender) = f.press();
    // Even with an outdated binding, the retired owner cannot adopt the new ring.
    assert_eq!(
        old_media.transmit_capture_end(&f.control, &mut f.roster, &new_sender, |_, _| {
            panic!("old connection")
        }),
        Err(Error::Inactive)
    );
    drop(old_media);
    assert!(!new_sender.is_closed());
    assert_eq!(new_input.capture(&PCM, 0), 1);

    let binding = f.binding();
    live.set(Some(binding));
    let fresh_frames = VoiceFrames::new([0x5a; 64].into(), LOCAL, IN, OUT);
    let mut media = Media::new(binding, f.local(), &live, fresh_frames).unwrap();
    assert_eq!(
        media.transmit_next(
            &f.control,
            &mut f.roster,
            &mut old_sender,
            &FakeClock::default(),
            |_, _| panic!("old capture"),
            |_, _| panic!("old frame"),
        ),
        Ok(None::<()>)
    );
    assert_eq!(
        media.transmit_capture_end(&f.control, &mut f.roster, &old_sender, |_, _| {
            panic!("old marker")
        }),
        Ok(None::<()>)
    );
}

#[test]
fn receive_preserves_remote_sequence_speaker_and_original_burst() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let stamp = f.observe_slots(2, LOCAL, REMOTE, OTHER_SLOT);
    let scope = f.scope();
    let server = bytes(SERVER);
    let end = bytes(SERVER_END);
    for (datagram, position, sequence) in [
        (&server, IN, 0xabcd),
        (
            &end,
            Position {
                packet_id: 0x1235,
                ..IN
            },
            0xabce,
        ),
    ] {
        let ingress = incoming(
            binding,
            datagram,
            Some(record(binding, datagram, position, scope, stamp)),
        );
        assert_eq!(
            media.receive(
                &f.control,
                &mut f.roster,
                ingress,
                |member, remote_sequence, speech, burst| {
                    assert_eq!(member, SPEAKER);
                    assert_eq!(remote_sequence, sequence);
                    assert_eq!(burst, BURST);
                    if sequence == 0xabcd {
                        let audio: Vec<_> = (0x80..=0x93).collect();
                        assert_eq!(speech, Speech::Audio(wire::OpusFrame::new(&audio).unwrap()));
                    } else {
                        assert_eq!(speech, Speech::End);
                    }
                },
            ),
            Ok(())
        );
    }
    assert_eq!(
        media.receive(
            &f.control,
            &mut f.roster,
            incoming(
                binding,
                &server,
                Some(record(binding, &server, IN, scope, stamp)),
            ),
            |_, _, _, _| panic!("replayed speech"),
        ),
        Err(Error::Framing(FrameError::UnexpectedPacketId))
    );
}

#[test]
fn receive_rejects_wrong_binding_wrong_source_and_plaintext_before_valid_voice() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
    let stamp = f.observe_slots(2, LOCAL, REMOTE, OTHER_SLOT);
    let scope = f.scope();
    let server = bytes(SERVER);
    let mut plaintext = [0; 16];
    plaintext[8..].copy_from_slice(&[0x12, 0x34, 0, 0xab, 0xcd, 0x43, 0x21, 4]);
    let other = Binding {
        session: binding.session + 1,
        ..binding
    };
    for (ingress, error) in [
        (incoming(other, &server, None), Error::WrongSource),
        (
            ReceivedVoice {
                source: ([192, 0, 2, 2], 9987).into(),
                ..incoming(binding, &server, None)
            },
            Error::WrongSource,
        ),
        (
            incoming(
                binding,
                &plaintext,
                Some(record(binding, &plaintext, IN, scope, stamp)),
            ),
            Error::Framing(FrameError::AuthenticationFailed),
        ),
    ] {
        assert_eq!(
            media.receive(&f.control, &mut f.roster, ingress, |_, _, _, _| panic!(
                "unverified speech"
            ),),
            Err(error)
        );
    }
    assert_eq!(
        media.receive(
            &f.control,
            &mut f.roster,
            incoming(
                binding,
                &server,
                Some(record(binding, &server, IN, scope, stamp)),
            ),
            |_, _, _, _| (),
        ),
        Ok(())
    );
}

#[test]
fn receive_requires_exact_packet_evidence_and_a_matching_current_speaker() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let old_scope = f.scope();
    let stamp = f.observe_slots(2, LOCAL, REMOTE, OTHER_SLOT);
    let scope = f.scope();
    let server = bytes(SERVER);
    let end = bytes(SERVER_END);
    let record = || record(binding, &server, IN, scope, stamp);
    for (evidence, error) in [
        (None, Error::MissingEvidence),
        (
            Some(PacketEvidence {
                datagram: &end,
                ..record()
            }),
            Error::EvidenceMismatch,
        ),
        (
            Some(PacketEvidence {
                position: Position {
                    generation: IN.generation + 1,
                    ..IN
                },
                ..record()
            }),
            Error::EvidenceMismatch,
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    scope: old_scope,
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::StaleScope),
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    room: id(99),
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::PacketOriginMismatch),
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    sender: OTHER,
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::UnmappedSpeaker),
        ),
        (
            Some(PacketEvidence {
                origin: PacketOrigin {
                    slot: OTHER_SLOT,
                    ..record().origin
                },
                ..record()
            }),
            Error::Room(wire::Error::PacketOriginMismatch),
        ),
    ] {
        let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
        assert_eq!(
            media.receive(
                &f.control,
                &mut f.roster,
                incoming(binding, &server, evidence),
                |_, _, _, _| panic!("unverified origin"),
            ),
            Err(error)
        );
    }
}

#[test]
fn receive_rejects_slotless_stale_missing_and_reassigned_slot_observations() {
    let mut f = Fixture::new();
    let binding = f.binding();
    let live = Cell::new(Some(binding));
    let server = bytes(SERVER);
    let reject = |f: &mut Fixture, stamp: Stamp| {
        let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
        let scope = f.scope();
        assert_eq!(
            media.receive(
                &f.control,
                &mut f.roster,
                incoming(
                    binding,
                    &server,
                    Some(record(binding, &server, IN, scope, stamp)),
                ),
                |_, _, _, _| panic!("slot lacks current authenticated evidence"),
            ),
            Err(Error::Room(wire::Error::UnmappedSpeaker))
        );
    };
    let original = f.observe_slots(2, LOCAL, REMOTE, OTHER_SLOT);
    let slotless = f.replace_members(3);
    reject(&mut f, slotless);
    reject(&mut f, original);

    let unused = NonZeroU16::new(7).unwrap();
    let moved = f.observe_slots(4, LOCAL, unused, OTHER_SLOT);
    reject(&mut f, moved);

    let reassigned = f.observe_slots(5, LOCAL, OTHER_SLOT, REMOTE);
    reject(&mut f, original);
    reject(&mut f, reassigned);

    let crossed_local = f.observe_slots(6, unused, REMOTE, OTHER_SLOT);
    reject(&mut f, crossed_local);
}

#[test]
fn receive_withdrawal_and_owner_drop_revoke_tracked_capture() {
    for withdraw_on_receive in [true, false] {
        let mut f = Fixture::new();
        let binding = f.binding();
        let live = Cell::new(Some(binding));
        let mut media = Media::new(binding, f.local(), &live, frames()).unwrap();
        let (mut input, mut sender) = f.press();
        assert_eq!(
            media.transmit_next(
                &f.control,
                &mut f.roster,
                &mut sender,
                &FakeClock::default(),
                |_, _| panic!("no queued capture"),
                |_, _| panic!("no queued capture"),
            ),
            Ok(None::<()>)
        );
        assert_eq!(input.capture(&PCM, 0), 1);
        if withdraw_on_receive {
            live.set(None);
            assert_eq!(
                media.receive(
                    &f.control,
                    &mut f.roster,
                    incoming(binding, &bytes(SERVER), None),
                    |_, _, _, _| panic!("withdrawn connection"),
                ),
                Err(Error::Inactive)
            );
            assert!(sender.is_closed());
        }
        drop(media);
        assert!(sender.is_closed());
        assert_eq!(input.capture(&PCM, 20), 0);
        assert_eq!(
            sender.transmit_next(&f.control, 20, |_, _| panic!("revoked PCM")),
            None::<()>
        );
    }
}
